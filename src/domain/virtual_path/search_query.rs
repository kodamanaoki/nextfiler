//! `search://` の検索条件と、その照合ロジック（#650 / #800）。
//!
//! 条件は「名前の部分一致（term）」「種類（type）」「更新日時（modified_since）」
//! 「内容の部分一致（content）」「空フォルダーのみ（empty）」の 5 つ。同じ条件を 2 つの
//! 表記で表す:
//!
//! - URL クエリ: `search://{base}?q=report&type=rs&modified_since=2026-01-01&content=VirtualPath`
//! - Omnibar のトークン文法: `report type:rs after:2026-01-01 content:VirtualPath`
//!
//! 双方から同じ [`SearchQuery`] を組み立て、双方へ書き戻せる（往復変換を型で保証する）。
//! 検索結果ロケーションの表示名にも Omnibar 表記を使うため、ユーザーが打った文法が
//! そのままタブ名に現れる。
//!
//! 内容一致（content）と空フォルダー（empty, #941）は、この型だけでは判定できない。
//! 前者はファイルの中身、後者は配下の再帰的な構成を読む必要があり、いずれも I/O を伴う。
//! そのためここでは条件の有無を [`SearchMatcher::content_needle`] /
//! [`SearchMatcher::empty_folders_only`] で公開するだけにとどめ、実際の読み取り・判定は
//! infrastructure 層（`SearchFileSystem`）が行う。

use crate::domain::file_system::FileItem;
use chrono::{Local, NaiveDate, TimeZone};
use std::time::SystemTime;

/// URL クエリと Omnibar トークンで共用する日付書式。
const DATE_FORMAT: &str = "%Y-%m-%d";

/// Omnibar トークン文法のキー。
const KEY_TYPE: &str = "type";
const KEY_AFTER: &str = "after";
/// `after:` の別名。URL クエリのキー名をそのまま打っても通るようにする。
const KEY_MODIFIED_SINCE: &str = "modified_since";
/// 内容検索のキー（#800）。URL クエリのキー名と同一。
const KEY_CONTENT: &str = "content";
/// 空フォルダー検索のキー（#941）。URL クエリのキー名と同一。
const KEY_EMPTY: &str = "empty";
/// [`KEY_EMPTY`] に指定できる唯一の値。将来 `empty:files`（0 バイトファイル）等を足せるよう、
/// 値を取る形にしておく（値が違えば条件なし扱い）。
const EMPTY_VALUE_FOLDERS: &str = "folders";

/// 拡張子グループ（`type=image` 等）。Dolphin の DolphinQuery 相当。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTypeGroup {
    Image,
    Audio,
    Video,
    Document,
    Archive,
    /// フォルダーのみ
    Folder,
    /// フォルダー以外すべて
    File,
}

impl FileTypeGroup {
    /// URL / Omnibar での表記。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Document => "document",
            Self::Archive => "archive",
            Self::Folder => "folder",
            Self::File => "file",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "image" => Some(Self::Image),
            "audio" => Some(Self::Audio),
            "video" => Some(Self::Video),
            "document" => Some(Self::Document),
            "archive" => Some(Self::Archive),
            "folder" => Some(Self::Folder),
            "file" => Some(Self::File),
            _ => None,
        }
    }

    /// このグループに属する拡張子（小文字・ドットなし）。
    /// `Folder` / `File` は拡張子ではなく項目の種別で判定するため空。
    fn extensions(&self) -> &'static [&'static str] {
        match self {
            Self::Image => &[
                "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "svg", "ico", "heic",
                "heif", "avif", "psd", "raw", "cr2", "nef", "arw", "dng",
            ],
            Self::Audio => &[
                "mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "opus", "wma", "aiff", "aif",
                "alac", "mid", "midi",
            ],
            Self::Video => &[
                "mp4", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm", "mpg", "mpeg", "mts",
                "m2ts", "ts", "3gp",
            ],
            Self::Document => &[
                "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "odt",
                "ods", "odp", "csv", "epub", "html", "htm", "xml", "json",
            ],
            Self::Archive => &[
                "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "lzh",
                "lha", "cab", "iso",
            ],
            Self::Folder | Self::File => &[],
        }
    }
}

/// `type` フィルタ。拡張子グループ指定と生の拡張子指定のどちらか。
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
fn extension_lower(item: &FileItem) -> Option<String> {
    item.path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
}

/// 検索条件（`search://` URL のクエリ部）。
/// 全条件が未指定（[`Self::is_empty`]）なら「何にも一致しない」を意味する。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    /// 検索語（ファイル名の部分一致、大文字小文字を区別しない）。空なら名前で絞らない。
    pub term: String,
    /// 種類。`None` なら種類で絞らない。
    pub file_type: Option<TypeFilter>,
    /// この日付（ローカルタイムの 00:00）以降に更新された項目のみ。`None` なら日時で絞らない。
    pub modified_since: Option<NaiveDate>,
    /// ファイル内容の部分一致（大文字小文字を区別しない literal）。空なら内容で絞らない（#800）。
    /// 照合には中身の読み取りが必要なため、判定は infrastructure 層が担う。
    pub content: String,
    /// 「実質空のフォルダー」だけを対象にする（#941）。真なら結果はフォルダーのみになり、
    /// ファイルは一切現れない。「実質空」＝ファイルを 1 つも含まず、含むサブフォルダーが
    /// すべて実質空であること。判定には配下の再帰走査が必要なため infrastructure 層が担う。
    pub empty_folders: bool,
}

impl SearchQuery {
    /// 名前の部分一致だけの条件。
    pub fn new(term: impl Into<String>) -> Self {
        Self {
            term: term.into(),
            ..Default::default()
        }
    }

    /// 条件が 1 つも指定されていないか。真なら走査しても意味がない（全件一致になってしまう）
    /// ため、呼び出し側は検索自体を打ち切る。
    pub fn is_empty(&self) -> bool {
        self.term.is_empty()
            && self.file_type.is_none()
            && self.modified_since.is_none()
            && self.content.is_empty()
            && !self.empty_folders
    }

    /// 1 回の走査で使い回す照合器を作る。検索語・内容語の小文字化と日付の絶対時刻への解決を、
    /// 項目ごとに繰り返さないための前処理。
    pub fn matcher(&self) -> SearchMatcher<'_> {
        SearchMatcher {
            query: self,
            term_lower: self.term.to_lowercase(),
            modified_since: self.modified_since.and_then(local_start_of_day),
            content_lower: self.content.to_lowercase(),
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
                    _ => {}
                }
            }
            words.push(token);
        }
        query.term = words.join(" ");
        query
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
        if !self.content.is_empty() {
            parts.push(format!("{KEY_CONTENT}:{}", self.content));
        }
        if self.empty_folders {
            parts.push(format!("{KEY_EMPTY}:{EMPTY_VALUE_FOLDERS}"));
        }
        parts.join(" ")
    }
}

/// 前処理済みの照合器（[`SearchQuery::matcher`] で作る）。
pub struct SearchMatcher<'a> {
    query: &'a SearchQuery,
    term_lower: String,
    modified_since: Option<SystemTime>,
    /// 小文字化済みの内容検索語（空なら内容条件なし）。
    content_lower: String,
}

impl SearchMatcher<'_> {
    /// 項目が**メタデータ条件**（名前・種類・更新日時）を満たすか。
    ///
    /// 内容条件（content）はここでは判定しない。中身の読み取り（I/O）が必要で、
    /// この照合器は基底 FS を持たないため、内容照合は [`Self::content_needle`] が返す
    /// 検索語を使って infrastructure 層が別途行う。
    pub fn matches(&self, item: &FileItem) -> bool {
        // term が空なら contains("") が常に true になるため、分岐せずそのまま通る。
        if !item.name.to_lowercase().contains(&self.term_lower) {
            return false;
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

    /// 「実質空のフォルダーのみ」条件が指定されているか（#941）。
    ///
    /// 真なら呼び出し側（infrastructure）は配下を後順に走査して実質空のフォルダーを求め、
    /// それだけを候補にしたうえで [`Self::matches`] の条件を追加の AND として適用する。
    pub fn empty_folders_only(&self) -> bool {
        self.query.empty_folders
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
fn local_start_of_day(date: NaiveDate) -> Option<SystemTime> {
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

    fn date(s: &str) -> NaiveDate {
        parse_date(s).expect("test date")
    }

    // ===== 種類フィルタ =====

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

    // ===== 照合 =====

    #[test]
    fn matcher_term_is_case_insensitive_substring() {
        let q = SearchQuery::new("REP");
        let m = q.matcher();
        assert!(m.matches(&file("Report.txt")));
        assert!(!m.matches(&file("notes.txt")));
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
        ] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert_eq!(q.to_omnibar_text(), text, "round-trip failed for {text:?}");
            assert_eq!(SearchQuery::parse_omnibar_text(&q.to_omnibar_text()), q);
        }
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

    // ===== 日付 =====

    #[test]
    fn date_roundtrips() {
        assert_eq!(format_date(date("2026-01-01")), "2026-01-01");
        assert_eq!(parse_date("2026-12-31"), Some(date("2026-12-31")));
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
}
