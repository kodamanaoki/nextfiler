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
//!
//! 項目そのものから組む `{name}` / `{name:<範囲>}` / `{ext}` / `{counter}` /
//! `{counter:<開始>+<増分>:<桁数><基数>}`（#1386）は第 3 の出所で、[`ItemContext`] から引く。
//! 元の名前の一部は名前として正しい文字列なので [`sanitize_value`] を通さず（前後の空白を
//! 落とすと部分文字列が壊れる）、空になっても値なしにしない（範囲外の切り出しは空が正しい）。

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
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
    /// `{name:<範囲>}` / `{counter:<指定>}` の指定が読めない（#1386）。保持するのは `{` `}` を
    /// 含むトークン全体（`{counter:+}`）。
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

/// 項目そのものから組む値の出所（`{name}` / `{ext}` / `{counter}`, #1386）。
#[derive(Clone, Copy, Debug)]
pub struct ItemContext<'a> {
    /// ルールが見る範囲で切り出した元の名前（拡張子を対象に含めないなら拡張子を除いた部分）。
    pub original: &'a str,
    /// 元の名前の拡張子（`.` 付き。無ければ空）。
    pub ext: &'a str,
    /// バッチ内の順序（0 始まり）。連番の採番に使う。
    pub index: usize,
}

/// 1 項目のトークン値の引き当て口。
#[derive(Clone, Copy, Debug)]
pub struct TokenLookup<'a> {
    pub names: PathNames<'a>,
    pub scanned: Scanned<'a>,
    /// 項目そのもの（#1386）。`None` なら `{name}` / `{ext}` / `{counter}` は値なし。
    pub item: Option<ItemContext<'a>>,
}

impl TokenLookup<'static> {
    /// どの値も持たない引き当て口（トークンはすべて値なし）。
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
    /// 所在の名前を持たず、背景読み取りの結果だけを持つ引き当て口。
    pub fn scanned(scanned: Scanned<'a>) -> Self {
        Self {
            names: PathNames::default(),
            scanned,
            item: None,
        }
    }

    /// 項目そのもの（[`ItemContext`]）を差し替えた写し。
    pub fn with_item(self, item: ItemContext<'a>) -> Self {
        Self {
            item: Some(item),
            ..self
        }
    }
}

/// `{name:<範囲>}` の範囲（#1386）。位置は **1 始まり・両端を含む**文字（Unicode スカラー値）
/// 単位で、負の値は末尾から数える（`-1` が最後の文字）。省略した端は先頭／末尾。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameRange {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl NameRange {
    /// 名前全体（`{name}`）。
    pub const ALL: Self = Self {
        start: None,
        end: None,
    };

    /// `2..5` / `3..` / `..5` / `-3..` / `4`（1 文字）を読む。`0` と数でないものは `None`。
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

    /// `s` から範囲を切り出す。範囲外は名前の端で切り詰め、始点が終点を越えたら空。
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

/// 連番の基数（#1386）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Radix {
    #[default]
    Decimal,
    /// 16 進・小文字（`{counter:x}`）。
    HexLower,
    /// 16 進・大文字（`{counter:X}`）。
    HexUpper,
}

/// `{counter:<開始>+<増分>:<桁数><基数>}` の指定（#1386。Total Commander の `[C10+5:3]` 相当）。
/// どの部分も省略でき、省略した値はダイアログの「連番」行の既定（[`CounterDefaults`]）に従う。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CounterSpec {
    pub start: Option<u64>,
    pub step: Option<u64>,
    pub width: Option<usize>,
    pub radix: Radix,
}

impl CounterSpec {
    /// `10+5:3x` の形を読む。各部は ASCII 数字だけで、書いたのに空（`+` だけ等）なら `None`。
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

    /// バッチ内 `index` 番目の番号を整形する。巨大な開始値・増分は飽和させ、桁数は
    /// [`MAX_ZERO_PAD_WIDTH`] で頭打ちにする。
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

/// `{counter}` の省略値（ダイアログの「連番」行, #1386）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterDefaults {
    pub start: u64,
    pub step: u64,
    /// ゼロ埋めの最小桁数。`0` ならゼロ埋めしない。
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
    /// 元の名前（の一部, #1386）。
    Name(NameRange),
    /// 元の拡張子（`.` 付き, #1386）。
    Ext,
    /// 連番（#1386）。
    Counter(CounterSpec),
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

    /// `{name}` / `{name:<範囲>}` / `{counter}` / `{counter:<指定>}`（#1386）。`{namex}` のような
    /// 別の名前は `Ok(None)`。指定が読めなければ [`TemplateError::InvalidToken`]。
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

    /// 項目そのもの（[`ItemContext`]）から組む値。対象外のトークンは `None`、項目が無ければ
    /// `Some(None)`（値なし）。
    fn item_value(&self, lookup: &TokenLookup<'_>) -> Option<Option<String>> {
        let item = lookup.item;
        Some(match self {
            Token::Name(range) => item.map(|i| range.slice(i.original)),
            Token::Ext => item.map(|i| i.ext.to_string()),
            Token::Counter(spec) => item.map(|i| spec.format(i.index)),
            _ => return None,
        })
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

    /// 背景読み取り（[`ItemFacts`]）の値を要るか。所在の名前はパスから、元の名前・連番は
    /// 項目そのものから組むので要らない。
    fn needs_scan(&self) -> bool {
        !matches!(
            self,
            Token::Parent | Token::Grandparent | Token::Name(_) | Token::Ext | Token::Counter(_)
        )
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
            // [`Self::item_value`] が引く（[`RenameTemplate::expand`] はここへ来させない）。
            Token::Name(_) | Token::Ext | Token::Counter(_) => None,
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

    /// 元の名前か拡張子（`{name}` / `{name:<範囲>}` / `{ext}`）を 1 つでも含むか。偽なら
    /// 元の名前を捨てて作り直すテンプレート（`{counter}` だけ等）で、拡張子も残らない。
    pub fn refers_to_original(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(Token::Name(_) | Token::Ext)))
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

    /// 省略した連番の指定（開始・増分・桁数）を `defaults` で埋めた写し（#1386）。`{counter}`
    /// の既定はテンプレートを組む側（ダイアログの「連番」行）が持つので、解析の後で当てる。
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
                    // 項目そのものから組む値は名前として正しい文字列なので正規化しない（#1386）。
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

    /// 項目そのものだけを持つ引き当て口（メタデータは読み込み中）。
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

    /// 落ちる条件: `{name}` / `{name:<範囲>}` / `{ext}` を含むのに偽になる、または含まないのに真になる。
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

    /// 落ちる条件: `{name:<範囲>}` の 1 始まり・両端を含む・負は末尾から・省略は端、の規則が
    /// 崩れる、または範囲外で panic する／空にならない。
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
        // 文字（Unicode スカラー値）単位で切る。バイト単位だと日本語の途中で切れて panic する。
        assert_eq!(expand_item("{name:2..3}", "写真の旅", 0).unwrap(), "真の");
    }

    /// 落ちる条件: `{name}` の値を [`sanitize_value`] に通して前後の空白を落とす（部分文字列が
    /// 壊れる）、または空の切り出しを値なしにする（範囲外の項目がスキップになる）。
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

    /// 落ちる条件: `{ext}` が `.` を落とす、または拡張子の無い名前で値なしになる。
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

    /// 落ちる条件: 項目の無い引き当て口で `{name}` 等を値ありにする（`apply` の素通し経路が
    /// 空文字列で名前を消す）。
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

    /// 落ちる条件: `{counter:<開始>+<増分>:<桁数>}` の各部の読み方、省略時の既定の当て方、
    /// 基数の切り替えのどれかが崩れる。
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
        // 既定を当てない（`with_counter_defaults` を通さない）ときは 1 始まり・増分 1・ゼロ埋めなし。
        assert_eq!(expand_item("{counter}", "x", 4).unwrap(), "5");
    }

    /// 落ちる条件: 巨大な開始値・増分・桁数で panic する、または桁数の上限が効かない。
    #[test]
    fn counter_saturates_and_caps_width() {
        let s = |t: &str, index| expand_item(t, "x", index).unwrap();
        assert_eq!(
            s(&format!("{{counter:{}+10}}", u64::MAX), 5),
            u64::MAX.to_string()
        );
        assert_eq!(s("{counter::999}", 0).len(), MAX_ZERO_PAD_WIDTH);
    }

    /// 落ちる条件: 読めない指定を黙って文字のまま残す（利用者が書き損じに気づけない）、
    /// または `{namex}` / `{counters}` のような別の名前をトークンとして読む。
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

    /// 落ちる条件: 正規表現の展開文字列に入る `{name}` の値の `$` を退避しない（名前の `$1` が
    /// キャプチャ参照として展開される）。
    #[test]
    fn name_value_escapes_dollar() {
        let t = RenameTemplate::parse_regex_replacement("{name}").unwrap();
        assert_eq!(
            t.expand(&item("a$1", "", 0), ValueEscape::Dollar).unwrap(),
            "a$$1"
        );
        // 直前が `$` の `{name}` は名前付きキャプチャ参照のまま（トークンにしない）。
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
