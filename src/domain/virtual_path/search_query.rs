//! `search://` の検索条件と、その照合ロジック（#650 / #800 / #1356）。
//!
//! 条件は「名前（term。部分一致またはワイルドカードマスク）」「種類（type）」「更新日時（modified_since / modified_before）」
//! 「ファイルサイズ（size）」「Win32 属性（attr）」「内容の部分一致（content）」
//! 「空フォルダーのみ（empty）」の 7 つ。同じ条件を 2 つの表記で表す:
//!
//! - URL クエリ: `search://{base}?q=report&type=rs&modified_since=2026-01-01&content=VirtualPath`
//! - Omnibar のトークン文法: `report type:rs after:2026-01-01 content:VirtualPath`
//!
//! 双方から同じ [`SearchQuery`] を組み立て、双方へ書き戻せる（往復変換を型で保証する）。
//! 検索結果ロケーションの表示名にも Omnibar 表記を使うため、ユーザーが打った文法が
//! そのままタブ名に現れる。
//!
//! 上の 7 つに加え、メタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:`
//! `album:`、#2572）を [`SearchQuery::metadata`] が持つ。文法と照合は `metadata_condition` に
//! 閉じており、値の読み取り（I/O）は [`SearchMatcher::metadata`] を受け取る側が担う。
//!
//! 内容一致（content）と空フォルダー（empty, #941）は、この型だけでは判定できない。
//! 前者はファイルの中身、後者は配下の再帰的な構成を読む必要があり、いずれも I/O を伴う。
//! そのためここでは条件の有無を [`SearchMatcher::content_needle`] /
//! [`SearchMatcher::empty_folders_only`] で公開するだけにとどめ、実際の読み取り・判定は
//! infrastructure 層（`SearchFileSystem`）が行う。

use super::metadata_condition::{MetadataConditions, MetadataMatcher};
use crate::domain::exclude_patterns::{ExcludePatternError, ExcludePatterns};
use crate::domain::file_system::FileItem;
use crate::domain::file_type_group::FileTypeGroup;
use crate::domain::name_matcher::{self, NameMatcher};
use chrono::{Local, NaiveDate, TimeZone};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// URL クエリと Omnibar トークンで共用する日付書式。
const DATE_FORMAT: &str = "%Y-%m-%d";

/// Omnibar トークン文法のキー。
const KEY_TYPE: &str = "type";
const KEY_AFTER: &str = "after";
/// `after:` の別名。URL クエリのキー名をそのまま打っても通るようにする。
const KEY_MODIFIED_SINCE: &str = "modified_since";
/// この日付のローカル 00:00 より前に更新された項目のみ（#1356）。URL クエリのキーは
/// `modified_before`（`after:` の URL キー `modified_since` と対になる形）。
const KEY_BEFORE: &str = "before";
/// `before:` の別名。`after:` ↔ `modified_since:` と同じく URL キー名でも通す。
const KEY_MODIFIED_BEFORE: &str = "modified_before";
/// ファイルサイズのキー（#1356）。URL クエリのキー名と同一。
const KEY_SIZE: &str = "size";
/// Win32 属性のキー（#1356）。URL クエリのキー名と同一。
const KEY_ATTR: &str = "attr";
/// 内容検索のキー（#800）。URL クエリのキー名と同一。
const KEY_CONTENT: &str = "content";
/// 空フォルダー検索のキー（#941）。URL クエリのキー名と同一。
const KEY_EMPTY: &str = "empty";
/// タグ絞り込みのキー（#1319）。URL クエリのキー名と同一。
///
/// 値は**タグ名**で、ID ではない。`tag://{id}` が ID を載せるのは次回起動でも復元するからで
/// （改名で迷子にならないため）、`search://` は復元しない**その場限りの条件**なので事情が違う。
/// 名前で持つと、打った文法がそのままタブ名に現れる（`type:` / `after:` と同じ往復規約）。
const KEY_TAG: &str = "tag";
/// 1 つの `tag:` トークン内で複数のタグを並べる区切り。カンマ区切りは **OR**、トークンを
/// 重ねると **AND**（`tag:a,b tag:c` ＝「a か b」かつ「c」）。GitHub の `label:` と同じ規約で、
/// Files のカンマ区切り複数指定（#1341）もこの形で通る。
const TAG_OR_SEPARATOR: char = ',';
/// [`KEY_EMPTY`] に指定できる唯一の値。将来 `empty:files`（0 バイトファイル）等を足せるよう、
/// 値を取る形にしておく（値が違えば条件なし扱い）。
const EMPTY_VALUE_FOLDERS: &str = "folders";
/// 検索の複数フォルダー基点のキー（#1400）。URL クエリのキー名と同一。値は `;` 区切りの
/// 複数要素（`in:a;b`）で、要素ごとに走査の起点を追加する。
const KEY_IN: &str = "in";
/// 除外パターンのキー（#1400）。URL クエリのキー名と同一。値の文法は
/// [`ExcludePatterns::parse`] に委ねる（コピー / 移動の `exclude` と同一の文法、#1406）。
const KEY_EXCLUDE: &str = "exclude";

/// `type` フィルター。拡張子グループ指定と生の拡張子指定のどちらか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeFilter {
    /// 拡張子グループ（`type=image`）
    Group(FileTypeGroup),
    /// 生の拡張子（`type=pdf`）。ドットなし・小文字で保持する。
    Extension(String),
}

impl TypeFilter {
    /// `type` の値を解釈する。グループ名に一致すればグループ、しなければ生の拡張子指定
    /// として扱う（`pdf` / `.pdf` のどちらの表記でも可）。グループ名（image/audio/…）は
    /// いずれも実在の拡張子と衝突しないため、この優先順で曖昧さは生じない。
    /// 値が空なら `None`（条件なし）。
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

    /// URL / Omnibar での表記。[`Self::parse`] で元の値へ戻る。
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

/// 項目の拡張子（小文字・ドットなし）。拡張子を持たなければ `None`。
///
/// 実名（`FileItem::name`）から取る（[`FileItem::extension_str`] 参照）。`path` から取ると
/// Google Drive / Box のようなフラット ID の FS で `gdrive://{id}` を見ることになり、
/// `type=pdf` が通常のファイルに一切一致しなくなる。
fn extension_lower(item: &FileItem) -> Option<String> {
    item.extension_str().map(|e| e.to_lowercase())
}

/// `size` フィルター（#1356）。演算子つき（`>` `>=` `<` `<=`）・範囲（`a..b`、両端含む）・
/// 裸の値（その値ちょうど）のいずれか。値はバイト数で保持する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeFilter {
    /// 裸の値。その値ちょうどに一致（`size:0` 等）。
    Exact(u64),
    /// `>`。指定値より大きい。
    Greater(u64),
    /// `>=`。指定値以上。
    AtLeast(u64),
    /// `<`。指定値より小さい。
    Less(u64),
    /// `<=`。指定値以下。
    AtMost(u64),
    /// `a..b`（両端含む）。
    Between(u64, u64),
}

/// `size` の値に使える単位。1024 進（`KB` = 1024 バイト）。大文字小文字は区別しない。
const SIZE_UNIT_KB: u64 = 1024;
const SIZE_UNIT_MB: u64 = SIZE_UNIT_KB * 1024;
const SIZE_UNIT_GB: u64 = SIZE_UNIT_MB * 1024;
const SIZE_UNIT_TB: u64 = SIZE_UNIT_GB * 1024;

impl SizeFilter {
    /// `size` の値を解釈する。`>10MB` / `>=10MB` / `<1KB` / `<=1KB` / `1MB..100MB`（両端含む）/
    /// `0`（裸＝その値ちょうど）のいずれか。空白は前後だけでなく演算子と数値の間にも許す
    /// （`>= 1 gb` も読める）。単位は大文字小文字を区別せず、小数も書ける（`1.5MB`）。
    /// 単位なしはバイト。範囲は下限 > 上限なら `None`。読めない値はすべて `None`（条件なし）。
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

    /// URL / Omnibar での表記。[`Self::parse`] で元の値へ戻る。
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

    /// バイト数 `size` がこの条件を満たすか。フォルダーかどうかはここでは見ない
    /// （呼び出し側の [`SearchMatcher::matches`] がフォルダーを弾く）。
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

/// `10MB` / `1.5kb` / `1536`（単位なし＝バイト）を解釈する。負値・空・未知の単位は `None`。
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

/// バイト数を「割り切れる最大単位」で書く（`10485760` → `10MB`、`1572864` → `1536KB`）。
/// どの単位でも割り切れなければ（`0` を含む）バイト数のまま書く。[`parse_size_bytes`] で
/// 元のバイト数へ戻る。
fn format_size_token(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (SIZE_UNIT_TB, "TB"),
        (SIZE_UNIT_GB, "GB"),
        (SIZE_UNIT_MB, "MB"),
        (SIZE_UNIT_KB, "KB"),
    ];
    if bytes == 0 {
        // `0` はどの単位でも割り切れてしまう（`0TB` になる）ので、バイト数のまま。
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

/// `attr` フィルターの値（#1356）。Win32 の `FILE_ATTRIBUTE_*` のうち、利用者が絞り込みたい
/// 3 つだけを表す（`FileItem::attributes` の生ビットを domain 外へそのまま出さない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAttribute {
    /// `FILE_ATTRIBUTE_HIDDEN`（0x2）。
    Hidden,
    /// `FILE_ATTRIBUTE_READONLY`（0x1）。
    ReadOnly,
    /// `FILE_ATTRIBUTE_SYSTEM`（0x4）。
    System,
}

impl FileAttribute {
    /// `hidden` / `readonly` / `system`（大文字小文字を区別しない）を解釈する。それ以外は `None`。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hidden" => Some(Self::Hidden),
            "readonly" => Some(Self::ReadOnly),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    /// URL / Omnibar での表記。[`Self::parse`] で元の値へ戻る。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
            Self::ReadOnly => "readonly",
            Self::System => "system",
        }
    }

    /// 対応する `FILE_ATTRIBUTE_*` のビット値。`windows` クレートには依存せず、
    /// [`FileItem::is_hidden`](crate::domain::file_system::FileItem::is_hidden) と同じく
    /// 定数を直書きする（domain は `windows` クレートに触れない）。
    pub fn bit(&self) -> u32 {
        match self {
            Self::Hidden => 0x0000_0002,
            Self::ReadOnly => 0x0000_0001,
            Self::System => 0x0000_0004,
        }
    }
}

/// `attr:` の値（`hidden,system`）を OR の群へ解釈する（#1356）。[`parse_tag_group`] と同じ形
/// ——前後の空白を落とし、未知の値は捨て、1 つも残らなければ `None`（条件なし扱い）。
/// URL クエリ側（`parser`）と共用する。
pub fn parse_attr_group(value: &str) -> Option<Vec<FileAttribute>> {
    let attrs: Vec<FileAttribute> = value
        .split(TAG_OR_SEPARATOR)
        .filter_map(FileAttribute::parse)
        .collect();
    (!attrs.is_empty()).then_some(attrs)
}

/// 検索条件（`search://` URL のクエリ部）。
/// 全条件が未指定（[`Self::is_empty`]）なら「何にも一致しない」を意味する。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    /// 検索語（大文字小文字を区別しない）。空（空白のみを含む）なら名前で絞らない。
    ///
    /// 読み方は即時フィルター（`/`）・タグ自動付与ルールと同じ [`NameMatcher`]（#2217）:
    /// `*` / `?` を含めばワイルドカードマスクの**全体一致**で `;` 区切りは OR、含まなければ
    /// 部分一致（#650 からの従来挙動）。`*` / `?` は Windows のファイル名に置けないので、
    /// **ローカル基底では**マスクへ倒しても既存の検索の意味は変わらない（名前に `?` を置ける
    /// Google Drive の起点では `what?` が「`what` + 1 文字の全体一致」に変わる。即時フィルターと
    /// 同じ規約に揃える方を取った）。文字列表現（URL の `q=` / Omnibar / タブ名）は入力のまま
    /// 往復する。
    pub term: String,
    /// 種類。`None` なら種類で絞らない。
    pub file_type: Option<TypeFilter>,
    /// この日付（ローカルタイムの 00:00）以降に更新された項目のみ。`None` なら日時で絞らない。
    pub modified_since: Option<NaiveDate>,
    /// この日付（ローカルタイムの 00:00）**より前**に更新された項目のみ（#1356）。`None` なら
    /// 日時で絞らない。[`modified_since`](Self::modified_since) と組み合わせると範囲になる。
    pub modified_before: Option<NaiveDate>,
    /// ファイルサイズ（#1356）。`None` ならサイズで絞らない。フォルダーは常に不一致
    /// （`size` はフォルダーの容量ではない）。
    pub size: Option<SizeFilter>,
    /// Win32 属性の絞り込み（#1356）。外側が **AND**、内側が **OR**（`tag:` と同じ
    /// 規約）。空なら絞らない。
    ///
    /// 属性を持たない FS（クラウド・書庫・SFTP/FTP は `attributes == 0`）ではどの値でも
    /// 不一致＝**その起点の検索は 0 件になる**。ごみ箱の `content:` のように起点側で断る
    /// 経路（`SearchUnsupported`）へは載せていない——属性を供給するかを FS が宣言する手段が
    /// 無く、クラウドはサーバー検索と再帰走査のどちらへ倒れても結果は同じ 0 件で、断っても
    /// 走査を省けるだけだからである。制約は利用者向け文書（features.md §3）に書く。
    pub attributes: Vec<Vec<FileAttribute>>,
    /// ファイル内容の部分一致（大文字小文字を区別しない literal）。空なら内容で絞らない（#800）。
    /// 照合には中身の読み取りが必要なため、判定は infrastructure 層が担う。
    pub content: String,
    /// 「実質空のフォルダー」だけを対象にする（#941）。真なら結果はフォルダーのみになり、
    /// ファイルは一切現れない。「実質空」＝ファイルを 1 つも含まず、含むサブフォルダーが
    /// すべて実質空であること。判定には配下の再帰走査が必要なため infrastructure 層が担う。
    pub empty_folders: bool,
    /// タグ絞り込み（#1319）。外側が **AND**、内側が **OR**（`tag:a,b tag:c` ＝
    /// 「a か b」かつ「c」）。空なら絞らない。値はタグ**名**（生の入力のまま持つ）。
    ///
    /// 照合には付与表（[`TagStore`](crate::domain::tag::TagStore)）が要るため、判定は
    /// infrastructure 層が担う（[`content`](Self::content) と同じ分担）。
    pub tags: Vec<Vec<String>>,
    /// 複数フォルダー基点（`in:`、#1400）。`in:` の生の綴りを要素ごとに持つ（`;` で割った
    /// 要素）。空なら基点は検索対象の base 自身のみ。ローカル基底での解決は
    /// [`Self::resolve_local_roots`] が担う（クラウド等の解決は infrastructure 層）。
    pub roots: Vec<String>,
    /// 除外パターン（`exclude:`、#1400）。値の文法はコピー / 移動の除外（#1406）と同一で、
    /// [`ExcludePatterns::parse`] が判定する。空なら除外しない。繰り返しトークンは `;` で
    /// 連結する（和集合）。
    pub exclude: String,
    /// 現在フォルダー配下の全項目を合流させる平坦化表示（#1424）。真なら他の条件が無くても
    /// 全件一致で走査する。[`is_empty`](Self::is_empty) で条件と数えるのはこのためで、
    /// 数えないと `list_directory` の「条件なしは 0 件で即終了」の関門に止められる。
    /// URL クエリ（`flatten=1`）のみで表し、Omnibar トークン文法は持たない——即時的な表示
    /// 切り替えであり、名前・種類などの絞り込み条件のように打ち込んで指定するものではない
    /// ため（タブ名にも現れない）。
    pub flatten: bool,
    /// メタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、#2572）。
    /// 値の読み取りに I/O が要るため、[`SearchMatcher::matches`] では判定しない
    /// （[`SearchMatcher::metadata`] を渡すところまでが役目）。
    pub metadata: MetadataConditions,
}

impl SearchQuery {
    /// 名前だけの条件。
    pub fn new(term: impl Into<String>) -> Self {
        Self {
            term: term.into(),
            ..Default::default()
        }
    }

    /// 条件が 1 つも指定されていないか。真なら走査しても意味がない（全件一致になってしまう）
    /// ため、呼び出し側は検索自体を打ち切る。
    ///
    /// `roots`（`in:`）と `exclude`（`exclude:`）は数えない——どちらも走査の**範囲**を絞るだけで、
    /// 「何を探すか」を指定しないため、これだけの入力では依然として全件一致になってしまう。
    pub fn is_empty(&self) -> bool {
        // 空白だけの検索語は [`NameMatcher::parse`] が `None`（名前条件なし）を返すので、
        // ここでも条件と数えない（数えると走査が「全件一致」で走る）。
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

    /// flatten だけが真で、他の条件が一切無いか（`roots` / `exclude` は走査**範囲**の指定
    /// であって「絞り込み条件」ではないため、[`is_empty`](Self::is_empty) と同じくここでも
    /// 無視する）。真なら結果ロケーションの表示名は「検索条件」でなく「対象フォルダー」で
    /// 表す（[`SearchFileSystem::label`](crate::infrastructure::search_filesystem::SearchFileSystem::label)
    /// が参照する）。
    pub fn is_flatten_only(&self) -> bool {
        self.flatten
            && Self {
                flatten: false,
                ..self.clone()
            }
            .is_empty()
    }

    /// サーバーサイド検索 API（#1301）へ渡す**唯一の検索語**。条件が 1 語も無ければ `None`。
    ///
    /// クラウドの検索 API はたいてい自由文の入力が 1 つしかなく（Graph の `q`、Dropbox の
    /// `query`、Box の `query`）、名前と内容を別々の条件として渡せない。そこで**内容語を
    /// 優先**する——名前条件は結果に対して
    /// [`SearchMatcher::matches`] で正確に効かせられるのに対し、内容はサーバーに聞くしか
    /// 確かめる術が無いためである。内容語が無ければ検索語を送る。
    ///
    /// 語が無い場合（`type:image` だけ、`after:` だけ）に `None` を返すのは、空の検索語を
    /// 受け付けるかどうかがサービスごとに違い、「全件返る」と「エラー」のどちらにも転ぶため。
    /// 呼び出し側（`supports_search`）はこれが `None` なら引き受けず、再帰走査へ譲る。
    ///
    /// **検索語がワイルドカードマスク（[`name_matcher::is_mask`]）のときも送らない**（#2217）。
    /// 各サービスの自由文検索で `*` / `?` がどう読まれるかは仕様に無く（リテラルに読めば
    /// 0 件、語の区切りに読めば無関係な項目が返る）、`;` の OR は 1 語に畳めない。名前条件は
    /// 再帰走査の後段（[`SearchMatcher::matches`]）で正確に効くので、`type:` だけの検索と
    /// 同じ走査経路へ倒す。内容語があればそちらを送り、名前は後段で絞る（従来どおり）。
    ///
    /// 正規表現の語（[`name_matcher::is_regex`]、`m/…/`）も同じ理由で送らない（#1444）。
    /// 各サービスの自由文検索に正規表現の語義は無く（`m/^img/` はそのままリテラルとして
    /// 0 件になる）、Everything の索引も別方言。名前条件は再帰走査の後段
    /// （`SearchMatcher::matches`）で正確に効くので、マスクと同じ走査経路へ倒す。
    pub fn server_search_needle(&self) -> Option<&str> {
        if !self.content.is_empty() {
            return Some(&self.content);
        }
        // 後段の照合器（`NameMatcher::parse`）と同じ形＝trim した語を送る。元の語のまま送ると
        // 先頭空白つきの候補が作られ、後段は候補を削ることしかできないので `report.txt` を
        // 回収できない（PR#2222 レビュー）。空白だけの語は名前条件でない（`is_empty` と同じ判定）。
        let term = self.term.trim();
        (!term.is_empty() && !name_matcher::is_mask(term) && !name_matcher::is_regex(term))
            .then_some(term)
    }

    /// 1 回の走査で使い回す照合器を作る。検索語の照合器の構築（小文字化・マスクの正規表現
    /// コンパイル）・内容語の小文字化・日付の絶対時刻への解決を、項目ごとに繰り返さないための
    /// 前処理。
    pub fn matcher(&self) -> SearchMatcher<'_> {
        SearchMatcher {
            query: self,
            name: NameMatcher::parse(&self.term),
            modified_since: self.modified_since.and_then(local_start_of_day),
            modified_before: self.modified_before.and_then(local_start_of_day),
            content_lower: self.content.to_lowercase(),
            metadata: (!self.metadata.is_empty()).then(|| self.metadata.matcher()),
        }
    }

    /// Omnibar の入力文字列（`report type:image after:2026-01-01`）を解釈する。
    ///
    /// 既知キーの `key:value` トークンだけを条件として消費し、残りのトークンを
    /// 空白 1 個で連結して term にする。未知キーを含むトークン（`C:\work` や
    /// `http://example.com` 等）は term の一部としてそのまま残る。既知キーでも値が
    /// 不正なら（`after:tomorrow` 等）その条件は未指定のままになる。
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
                        // 空の値や未知の値だけの群は条件なし扱い（`tag:` と同じ規約）。
                        if let Some(group) = parse_attr_group(value) {
                            query.attributes.push(group);
                        }
                        continue;
                    }
                    KEY_CONTENT => {
                        // 内容語は空白区切りの 1 トークンのみ（type:/after: と同じ制約）。
                        // 空の値（`content:`）は条件なし扱いにする。
                        query.content = value.to_string();
                        continue;
                    }
                    KEY_EMPTY => {
                        query.empty_folders = parse_empty(value);
                        continue;
                    }
                    KEY_TAG => {
                        // 空の値（`tag:`）や区切りだけ（`tag:,`）は条件なし扱い。空の群を
                        // 積むと「どのタグにも一致しない」＝常に 0 件になる。
                        if let Some(group) = parse_tag_group(value) {
                            query.tags.push(group);
                        }
                        continue;
                    }
                    KEY_IN => {
                        // 繰り返しは和集合（追記）。空の要素・値が空（`in:` / `in:;`）は
                        // 何も足さない。
                        query.roots.extend(parse_root_group(value));
                        continue;
                    }
                    KEY_EXCLUDE => {
                        // 読めない値（`Err` / 空値の `Ok(None)`）は既存のトークン文法規則と
                        // 同じく条件なし扱い（`ItemCondition` の `dropped` 網へは
                        // `unreadable_condition_tokens` 側で報告する）。繰り返しは `;` で連結
                        // （和集合）。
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
                        // メタデータ条件（#2572）。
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

    /// [`Self::parse_omnibar_text`] が**既知キーなのに値を読めず黙って捨てる**トークン
    /// （`after:tomorrow` / `size:big` / 値が空の `type:` / `attr:bogus` 等）を、入力の綴りのまま返す。
    ///
    /// 即時フィルターは打鍵ごとに評価するので、入力途中の読めない値を条件なしへ倒すのが正しい
    /// （#1356）。一方、保存した条件でファイルを運ぶ入口（#1451 の条件付きコピー / 移動）では、
    /// 捨てた条件のぶん**利用者の意図より多く**運ぶことになるので、この一覧で先に断る。
    ///
    /// 判定は `parse_omnibar_text` と**同じパーサー**を 1 トークンずつ当てる。`attr:` は群の中の
    /// 値が 1 つでも未知なら読めないとする（`parse_attr_group` は未知の値を捨てて残りで OR を
    /// 組むので、綴りを間違えた値が黙って消える）。
    ///
    /// `content:` / `empty:` / `tag:` も**値が読めないときだけ**ここで返す（空の `content:`・
    /// `folders` 以外の `empty:`・区切りだけの `tag:,`）。値が読めるときは条件として残り、
    /// 評価に I/O が要るという別の理由で `ItemCondition::parse` が `dropped` に報告する——
    /// 値が読めないと条件が残らないので `dropped` にも載らず、どちらの網も素通りする
    /// （PR#2239 再レビュー: `*.log empty:bogus` が `*.log` として通った）。**既知キーは全部
    /// ここに腕を持つ**こと。キーを足したら、この関数にも同じ腕を足す。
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
                    // メタデータ条件（#2572）。
                    other => MetadataConditions::unreadable(other, value).unwrap_or(false),
                }
            })
            .map(str::to_string)
            .collect()
    }

    /// Omnibar のトークン文法での表記。[`Self::parse_omnibar_text`] で元の条件へ戻る。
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

    /// `exclude` を解析した [`ExcludePatterns`]（#1400）。空なら `None`。
    ///
    /// 格納時点で [`ExcludePatterns::parse`] が通ったものしか `exclude` に入らないため
    /// （[`Self::parse_omnibar_text`] / URL パーサーの規約）、ここでの `Err` は実質起こらないが、
    /// 起きても呼び出し側を壊さないよう `None`（除外なし）に倒す。
    pub fn exclude_patterns(&self) -> Option<ExcludePatterns> {
        if self.exclude.is_empty() {
            return None;
        }
        ExcludePatterns::parse(&self.exclude).ok().flatten()
    }

    /// Omnibar 入力テキスト中の `exclude:` トークンのうち、[`ExcludePatterns::parse`] が読めない
    /// と答えた最初のパターン（途中に区切りを含む要素）を返す（#1400）。検索の確定時に、読めない
    /// 除外条件をトーストで断るために使う——[`Self::parse_omnibar_text`] はそれを条件なしへ倒す
    /// ので、黙って進むと除外したつもりの配下が結果に並ぶ。読めるトークン・値が空のトークン
    /// （条件なし）では `None`。
    pub fn unreadable_exclude_pattern(text: &str) -> Option<String> {
        text.split_whitespace().find_map(|token| {
            let (key, value) = token.split_once(':')?;
            if key.to_ascii_lowercase() != KEY_EXCLUDE {
                return None;
            }
            // 失敗の種類を足したら、ここで断るかどうかを決め直す（網羅的に書いて黙って
            // 素通しさせない）。
            match ExcludePatterns::parse(value) {
                Ok(_) => None,
                Err(ExcludePatternError::PathSeparator(pattern)) => Some(pattern),
            }
        })
    }

    /// `roots`（`in:`）をローカル基底 `base` を起点に解決する（#1400）。純粋関数——I/O はしない。
    ///
    /// `roots` が空なら `base` 自身の 1 要素。各要素は次の順で解釈する:
    /// 1. `://` を含めば [`RootError::NotLocal`]（クラウド等の URL は別途 infrastructure 層が扱う）。
    /// 2. ドライブ文字＋コロンのみ（`D:`）ならそのドライブのルート（`D:\`）。
    /// 3. 絶対パス（`C:\...` / UNC `\\server\share\...`）はそのまま。
    /// 4. それ以外（相対・ルート相対）は `base` からの相対として解決する。
    ///
    /// 解決した結果がドライブ（`C:\`）か UNC（`\\server\share`）の絶対パスにならなければ
    /// [`RootError::NotLocal`]。ドライブ相対（`D:foo`。プロセスが持つ D: の作業フォルダー基準で
    /// 決まる）や `\\?\Volume{…}` のような頭は、「場所」列の段にも起点の同一性にも落とせない。
    ///
    /// 区切りは `\` に揃え、`.` / `..` を字句的に正規化してから、大文字小文字を無視した
    /// 成分単位の前方一致で重複・包含を除く。**向きに依らない**——後に書いた起点が既に残した
    /// 起点の親（`in:a\sub;a`）なら、残した方を取り除いて親を足す（親の走査が子の配下を
    /// もう一度拾い、同じ行が 2 回並ぶのを防ぐ）。順序は残った起点の入力順。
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

/// `path` がドライブ（`C:\…`）か UNC（`\\server\share\…`）の絶対パスか。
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

/// [`SearchQuery::resolve_local_roots`] の失敗理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootError {
    /// ローカル基底では解決できない起点（クラウド等の URL）。
    NotLocal(String),
}

/// `element` がドライブ文字＋コロンのみ（`D:`）か。
fn is_drive_only(element: &str) -> bool {
    let bytes = element.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// `.` を取り除き、`..` は直前の通常成分（`Normal`）を取り除く形で字句的に正規化する
/// （Prefix / RootDir は越えない）。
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

/// `ancestor` が `other` と同一、または `other` の祖先か（成分単位の前方一致・大文字小文字を
/// 無視）。起点の「場所」の前置きを組む側（`search_filesystem::local_root_prefix`）も同じ比較を
/// 使う——比較規則が食い違うと、ここで同じと判定した起点を向こうが「基点の外」と扱う。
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

/// `in:` の値（`src;D:\data`）を `;` で割り、前後の空白を落とした非空要素の列にする（#1400）。
/// 1 つも残らなければ空の `Vec`（＝条件なし）。URL クエリ側（`parser`）と共用する。
pub fn parse_root_group(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `tag:` の値（`作業中,あとで読む`）を OR の群へ解釈する（#1319）。
///
/// 前後の空白を落とし、空の要素は捨てる。1 つも残らなければ `None`（条件なし扱い）——空の群を
/// 積むと「どのタグにも一致しない」になり、`tag:` と打ち間違えただけで 0 件になる。
/// URL クエリ側（`parser`）と共用する。
pub fn parse_tag_group(value: &str) -> Option<Vec<String>> {
    let names: Vec<String> = value
        .split(TAG_OR_SEPARATOR)
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    (!names.is_empty()).then_some(names)
}

/// 前処理済みの照合器（[`SearchQuery::matcher`] で作る）。
pub struct SearchMatcher<'a> {
    query: &'a SearchQuery,
    /// 名前の照合器（#2217）。`None` なら名前で絞らない（term が空か空白のみ）。
    name: Option<NameMatcher>,
    modified_since: Option<SystemTime>,
    /// [`SearchQuery::modified_before`] を絶対時刻へ解決したもの（#1356）。
    modified_before: Option<SystemTime>,
    /// 小文字化済みの内容検索語（空なら内容条件なし）。
    content_lower: String,
    /// メタデータ条件の照合器（#2572）。条件が無ければ `None`。
    metadata: Option<MetadataMatcher>,
}

impl SearchMatcher<'_> {
    /// 項目が**メタデータ条件**（名前・種類・更新日時・サイズ・属性）を満たすか。
    ///
    /// 内容条件（content）はここでは判定しない。中身の読み取り（I/O）が必要で、
    /// この照合器は基底 FS を持たないため、内容照合は [`Self::content_needle`] が返す
    /// 検索語を使って infrastructure 層が別途行う。
    pub fn matches(&self, item: &FileItem) -> bool {
        // 名前条件が無ければ名前を見ない。小文字化の割り当てが項目ごとに走るので、
        // 即時フィルター（`ItemCondition` は term を空にした条件でこれを組む）が打鍵ごとに
        // 全件を通すときにここで省く（#1356）。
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
            // 更新日時が取れない項目は条件を満たすと確認できないため除外する。
            if item.last_modified.is_none_or(|m| m < since) {
                return false;
            }
        }
        if let Some(before) = self.modified_before {
            // `after:` と同じ倒し方: 更新日時が取れない項目は満たすと確認できないため除外。
            if item.last_modified.is_none_or(|m| m >= before) {
                return false;
            }
        }
        if let Some(size) = &self.query.size {
            // `size` はフォルダーの容量ではないため、フォルダーは常に不一致。
            if item.is_dir() || !size.matches(item.size) {
                return false;
            }
        }
        if !self.query.attributes.is_empty() {
            // 外側 AND・内側 OR（`tag:` と同じ規約）。属性を持たない FS は 0 なので常に不一致。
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

    /// 内容条件が指定されていれば、小文字化済みの検索語を返す（#800）。
    /// 呼び出し側（infrastructure）は [`Self::matches`] 通過後にこの語でファイル内容を
    /// 走査し、内容条件を追加の AND として適用する。`None` なら内容で絞らない。
    pub fn content_needle(&self) -> Option<&str> {
        if self.content_lower.is_empty() {
            None
        } else {
            Some(&self.content_lower)
        }
    }

    /// メタデータ条件（#2572）の照合器。条件が無ければ `None`。
    ///
    /// [`matches`](Self::matches) では判定しない。値の読み取り（EXIF・タグ等のプロパティ取得）が
    /// I/O を伴うため、[`content_needle`](Self::content_needle) と同じく、条件を渡すところまでが
    /// 役目。読んだ値に対する判定は [`MetadataMatcher::matches`] を呼び出し側が当てる。
    pub fn metadata(&self) -> Option<&MetadataMatcher> {
        self.metadata.as_ref()
    }

    /// 「実質空のフォルダーのみ」条件が指定されているか（#941）。
    ///
    /// 真なら呼び出し側（infrastructure）は配下を後順に走査して実質空のフォルダーを求め、
    /// それだけを候補にしたうえで [`Self::matches`] の条件を追加の AND として適用する。
    pub fn empty_folders_only(&self) -> bool {
        self.query.empty_folders
    }

    /// タグ条件（#1319）。外側が AND、内側が OR。空なら絞らない。
    ///
    /// [`matches`](Self::matches) では判定しない。項目 → 付与の照合には付与表と、項目から
    /// 同一性キーを導く規則（`item_location` の単一ソース）が要り、どちらも domain には無い。
    /// [`content_needle`](Self::content_needle) と同じく、条件を渡すところまでが役目。
    pub fn required_tags(&self) -> &[Vec<String>] {
        &self.query.tags
    }
}

/// `empty` の値を解釈する。`folders`（大文字小文字を区別しない）のときだけ条件ありとみなし、
/// それ以外（未知の値・空）は条件なし扱いにする。URL クエリ側（`parser`）と共用する。
pub fn parse_empty(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(EMPTY_VALUE_FOLDERS)
}

/// `YYYY-MM-DD` を解釈する。不正な表記なら `None`（条件なし扱い）。
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), DATE_FORMAT).ok()
}

/// 日付を `YYYY-MM-DD` へ書き出す。[`parse_date`] で元の日付へ戻る。
pub fn format_date(date: NaiveDate) -> String {
    date.format(DATE_FORMAT).to_string()
}

/// 日付をローカルタイムのその日 00:00 の絶対時刻へ解決する。
/// DST の切り替えで 00:00 が存在しない日付では、その日の最も早い時刻を採用する。
pub(super) fn local_start_of_day(date: NaiveDate) -> Option<SystemTime> {
    let naive = date.and_hms_opt(0, 0, 0)?;
    let local = Local.from_local_datetime(&naive).earliest()?;
    Some(SystemTime::from(local))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;
    use std::time::Duration;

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

    // ===== 種類フィルター =====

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
        // `.PDF` も `pdf` も同じ条件に落ちる（as_value で正規表記へ書き戻る）。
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
        // 拡張子つきの名前のフォルダー（例: `assets.img`）は内容グループに含めない。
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
        // `type=archive` はグループ、`type=zip` は拡張子。両者は別条件として共存する。
        assert!(TypeFilter::parse("archive").unwrap().matches(&file("a.7z")));
        assert!(!TypeFilter::parse("zip").unwrap().matches(&file("a.7z")));
    }

    #[test]
    fn type_filter_reads_the_extension_from_the_display_name() {
        // Google Drive / Box は `path` が `gdrive://{id}` / `box://{id}` の不透明 ID で拡張子を
        // 持たない。`path` から拡張子を取ると、これらの FS では `type=` が通常のファイルに
        // 一切一致しなくなる（PR#1285 レビュー P2）。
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
        // ID に紛れ込んだ `.` を拡張子と誤読しない。
        let misleading = flat("README", "gdrive://abc.pdf");
        assert!(!TypeFilter::parse("pdf").unwrap().matches(&misleading));
    }

    // ===== サイズフィルター（size, #1356） =====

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
        // 演算子と数値・単位の間、前後の空白は許す。大文字小文字も区別しない。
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

    // ===== 照合 =====

    #[test]
    fn matcher_term_is_case_insensitive_substring() {
        let q = SearchQuery::new("REP");
        let m = q.matcher();
        assert!(m.matches(&file("Report.txt")));
        assert!(!m.matches(&file("notes.txt")));
    }

    /// `*` / `?` を含む検索語はマスクの全体一致（#2217）。部分一致のままだと `*.docx` は
    /// 0 件（名前に `*` は置けない）で、`a.docx.bak` の除外も効かない。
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

        // 文字集合はマスクのときだけ効く（`NameMatcher` の規約: 角括弧だけでは切り替えない）。
        let q = SearchQuery::new("img[0-9]*.png");
        let m = q.matcher();
        assert!(m.matches(&file("img3_final.png")));
        assert!(!m.matches(&file("imgx.png")));
        let q = SearchQuery::new("[2024]");
        assert!(q.matcher().matches(&file("x[2024]report.txt")));
    }

    /// `;` 区切りは OR（即時フィルターと同じ読み方）。
    #[test]
    fn matcher_semicolon_ors_masks() {
        let q = SearchQuery::new("*.jpg;*.png");
        let m = q.matcher();
        assert!(m.matches(&file("photo.jpg")));
        assert!(m.matches(&file("photo.PNG")));
        assert!(!m.matches(&file("photo.gif")));
        // マスクでなければ `;` は文字そのもの（`a;b` は Windows で有効な名前）。
        let q = SearchQuery::new("a;b");
        let m = q.matcher();
        assert!(m.matches(&file("xa;b.txt")));
        assert!(!m.matches(&file("a.txt")));
    }

    /// 空白だけの検索語は名前条件なし（`NameMatcher::parse` と同じ倒し方）。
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

    /// マスクはサーバーへ送らない（#2217）——自由文検索での `*` / `?` の読みは仕様に無く、
    /// `;` の OR は 1 語に畳めない。`None` で走査へ倒し、名前は後段の照合器で絞る。
    /// 内容語があればそちらを送る（名前がマスクでも同じ）。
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
        // 空白だけの語は名前条件でない（`is_empty` と同じ判定）。前後空白は後段の照合器と
        // 同じく落として送る（元の語のまま送ると後段が回収できない候補になる）。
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

    /// 正規表現の語も同じ理由でサーバーへ送らない（#1444）——`m/^r/` は自由文検索でも
    /// Everything の索引でもリテラルにしか読まれず、走査経路の後段でしか正確に効かない。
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
        // 名前は合うが種類が違う
        assert!(!m.matches(&file("report.txt")));
        // 種類は合うが名前が違う
        assert!(!m.matches(&file("holiday.png")));
    }

    #[test]
    fn matcher_modified_since_includes_the_boundary_day() {
        let since = date("2026-01-01");
        let start = local_start_of_day(since).expect("local midnight");
        let q = SearchQuery {
            modified_since: Some(since),
            ..Default::default()
        };
        let m = q.matcher();
        // 当日 00:00 ちょうどは含む（以降＝境界を含む）
        assert!(m.matches(&modified(file("a.txt"), start)));
        assert!(m.matches(&modified(file("b.txt"), start + Duration::from_secs(1))));
        assert!(!m.matches(&modified(file("c.txt"), start - Duration::from_secs(1))));
    }

    #[test]
    fn matcher_modified_since_excludes_items_without_timestamp() {
        // 更新日時が取れない項目は条件を満たすと確認できないため除外する。
        let q = SearchQuery {
            modified_since: Some(date("2026-01-01")),
            ..Default::default()
        };
        assert!(!q.matcher().matches(&file("unknown.txt")));
    }

    // ===== 更新日時 before（#1356） =====

    #[test]
    fn before_excludes_that_day_and_unknown_mtime() {
        let before = date("2026-01-02");
        let day_start = local_start_of_day(before).expect("local midnight");
        let q = SearchQuery {
            modified_before: Some(before),
            ..Default::default()
        };
        let m = q.matcher();
        // その日の前日 23:59 は含む（より前）。
        assert!(m.matches(&modified(
            file("a.txt"),
            day_start - Duration::from_secs(60)
        )));
        // その日 00:00 ちょうどは含まない（境界日は除く）。
        assert!(!m.matches(&modified(file("b.txt"), day_start)));
        // 更新日時が取れない項目は条件を満たすと確認できないため除外する。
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
        let jan_15 = local_start_of_day(date("2026-01-15")).expect("local midnight");
        assert!(m.matches(&modified(file("in_range.txt"), jan_15)));
        let before_range = local_start_of_day(date("2025-12-31")).expect("local midnight");
        assert!(!m.matches(&modified(file("too_old.txt"), before_range)));
        let after_range = local_start_of_day(date("2026-02-01")).expect("local midnight");
        assert!(!m.matches(&modified(file("too_new.txt"), after_range)));
    }

    // ===== 属性フィルター（attr, #1356） =====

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

    // ===== Omnibar トークン文法 =====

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
        // `C:\work` や URL のような未知キーのトークンは検索語の一部として残す。
        let q = SearchQuery::parse_omnibar_text(r"C:\work http://example.com");
        assert_eq!(q.term, r"C:\work http://example.com");
        assert!(q.file_type.is_none());
    }

    #[test]
    fn omnibar_text_ignores_invalid_filter_values() {
        // 既知キーだが値が不正: そのトークンは消費され、条件は未指定のままになる。
        let q = SearchQuery::parse_omnibar_text("report after:tomorrow");
        assert_eq!(q.term, "report");
        assert_eq!(q.modified_since, None);
    }

    // ===== 内容検索（content, #800） =====

    #[test]
    fn omnibar_text_parses_content_token() {
        let q = SearchQuery::parse_omnibar_text("report type:rs content:VirtualPath");
        assert_eq!(q.term, "report");
        assert_eq!(q.file_type, Some(TypeFilter::Extension("rs".into())));
        assert_eq!(q.content, "VirtualPath");
    }

    #[test]
    fn omnibar_text_content_is_a_single_token() {
        // 内容語は空白区切りの 1 トークン（type:/after: と同じ制約）。残りは term になる。
        let q = SearchQuery::parse_omnibar_text("content:hello world");
        assert_eq!(q.content, "hello");
        assert_eq!(q.term, "world");
    }

    #[test]
    fn omnibar_text_empty_content_is_no_condition() {
        // `content:` だけ（値が空）は条件なし扱い。
        let q = SearchQuery::parse_omnibar_text("content:");
        assert!(q.content.is_empty());
        assert!(q.is_empty());
    }

    #[test]
    fn content_needle_lowercases_and_reports_presence() {
        // 内容語は照合器で小文字化して公開する。空なら None。
        let q = SearchQuery {
            content: "VirtualPath".into(),
            ..Default::default()
        };
        assert_eq!(q.matcher().content_needle(), Some("virtualpath"));
        assert_eq!(SearchQuery::default().matcher().content_needle(), None);
    }

    #[test]
    fn content_condition_makes_query_non_empty() {
        // 内容条件だけでも走査対象になる（is_empty で打ち切らない）。
        assert!(
            !SearchQuery {
                content: "foo".into(),
                ..Default::default()
            }
            .is_empty()
        );
    }

    // ===== 空フォルダー検索（empty, #941） =====

    #[test]
    fn omnibar_text_parses_empty_folders_token() {
        let q = SearchQuery::parse_omnibar_text("tmp empty:folders");
        assert_eq!(q.term, "tmp");
        assert!(q.empty_folders);
    }

    #[test]
    fn omnibar_text_empty_key_accepts_only_folders_value() {
        // 既知キーだが値が `folders` でなければ条件なし（トークンは消費され term に残らない）。
        for text in ["empty:files", "empty:", "empty:1"] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert!(!q.empty_folders, "should reject {text:?}");
            assert_eq!(q.term, "", "token should be consumed for {text:?}");
        }
        // 値の大文字小文字は区別しない。
        assert!(SearchQuery::parse_omnibar_text("empty:Folders").empty_folders);
    }

    #[test]
    fn empty_folders_condition_makes_query_non_empty() {
        // 空フォルダー条件だけでも走査対象になる（is_empty で打ち切らない）。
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
        // 空判定は infrastructure 層の担当で、matcher は名前・種類・更新日時だけを見る。
        // `empty:folders` 単独ならフォルダーもファイルも素通りする（絞り込みは走査側が行う）。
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
        // `size:>10MB` の表記のまま戻ること（割り切れる最大単位に丸めて別表記にならない）。
        assert!(back.contains("size:>10MB"), "{back:?}");
        assert_eq!(SearchQuery::parse_omnibar_text(&back), q);
    }

    // ===== タグ絞り込み（#1319） =====

    /// カンマ区切りは **OR**、トークンを重ねると **AND**（GitHub の `label:` と同じ規約）。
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

    /// 空の値（`tag:`）や区切りだけ（`tag:,`）は条件なし扱い。空の群を積むと「どのタグにも
    /// 一致しない」＝打ち間違えただけで 0 件になる。
    #[test]
    fn an_empty_tag_token_is_no_condition() {
        for text in ["tag:", "tag:,", "tag: ,  ,"] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert!(q.tags.is_empty(), "{text:?}");
        }
        // 名前の前後の空白は落とす。
        assert_eq!(
            SearchQuery::parse_omnibar_text("tag:作業中,,重要").tags,
            vec![vec!["作業中".to_string(), "重要".to_string()]]
        );
    }

    /// タグ条件だけの検索も「条件あり」。空扱いにすると走査そのものが打ち切られる。
    #[test]
    fn a_tag_condition_makes_the_query_non_empty() {
        let q = SearchQuery::parse_omnibar_text("tag:作業中");
        assert!(!q.is_empty());
        // 照合器は条件を渡すところまでを担う（判定は infrastructure）。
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

    // ===== 日付 =====

    #[test]
    fn date_roundtrips() {
        assert_eq!(format_date(date("2026-01-01")), "2026-01-01");
        assert_eq!(parse_date("2026-12-31"), Some(date("2026-12-31")));
    }

    /// 既知キーで値が読めないトークンだけを入力の綴りのまま返す（#1451）。読めるトークン・
    /// 未知キー・`content:` 等は返さない。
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

    // ===== 複数フォルダー基点（in） / 除外パターン（exclude, #1400） =====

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

    /// 重なりの除去は向きに依らない（セルフレビュー high）。後に書いた起点が親なら、先に残した
    /// 子を取り除く——残すと親の走査が子の配下をもう一度拾い、同じ行が 2 回並ぶ。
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

    /// ドライブ相対（`D:foo`）とドライブ・UNC 以外の頭（`\\?\Volume{…}`）は起点にしない。前者は
    /// プロセスが持つ作業フォルダーで行き先が変わり、後者は「場所」列の段に落とせない。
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

    // ===== メタデータ条件（#2572） =====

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

        // `search://` URL の往復（キー名は Omnibar と同一）。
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

    /// URL 側の前後空白つきテキスト値（`title=%20foo%20`）は `foo` と同じ条件になる。空白のみは
    /// 条件なし（読めない値）。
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
            panic!("search:// として読めない: {padded}");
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
        // 重複は後勝ち。
        let q = SearchQuery::parse_omnibar_text("width:>1 width:<5");
        assert_eq!(
            q.metadata.width,
            crate::domain::virtual_path::CountFilter::parse("<5")
        );
    }
}
