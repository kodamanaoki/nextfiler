use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::DROPBOX_HOME_URL;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Deserialize, Debug)]
pub struct DropboxEntry {
    // POST /2/files/upload の応答（FileMetadata 単体）には ".tag" が含まれない。
    // list_folder 等の union 応答にのみ付与されるため default 化して両方を受ける。
    // 空文字のとき to_file_item は File 扱い（tag == "folder" 判定）。
    #[serde(rename = ".tag", default)]
    pub tag: String,
    pub name: String,
    pub path_display: Option<String>,
    #[serde(default)]
    pub size: u64,
    pub server_modified: Option<String>,
}

#[derive(Deserialize)]
pub struct ListFolderResponse {
    pub entries: Vec<DropboxEntry>,
    pub cursor: String,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub struct ListFolderContinueResponse {
    pub entries: Vec<DropboxEntry>,
    pub cursor: String,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub struct CreateFolderResult {
    pub metadata: DropboxEntry,
}

/// `files/search_v2` / `files/search/continue_v2` の応答（#1301）。
///
/// `cursor` は `has_more` が真のときだけ意味を持つ。
#[derive(Deserialize)]
pub struct SearchV2Response {
    pub matches: Vec<SearchV2Match>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
pub struct SearchV2Match {
    pub metadata: SearchV2MatchMetadata,
}

/// `MetadataV2` union。`.tag` が `metadata` のときだけ実体を持つ（`deleted` 等は持たない）。
#[derive(Deserialize)]
pub struct SearchV2MatchMetadata {
    #[serde(default)]
    pub metadata: Option<DropboxEntry>,
}

impl DropboxEntry {
    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.tag == "folder" {
            FileType::Directory
        } else {
            FileType::File
        };

        let item_url = self
            .path_display
            .as_deref()
            .map(path_display_to_url)
            .unwrap_or_else(|| DROPBOX_HOME_URL.to_string());

        let last_modified = self.server_modified.as_deref().and_then(parse_dropbox_time);

        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(item_url),
            file_type,
            size: self.size,
            last_modified,
            // 作成日時（#1500）は未供給。Dropbox のメタデータに「作成日時」に相当する項目は
            // 無い（`client_modified` はクライアント側の更新日時であって作成日時ではない）。
            created: None,
            attributes: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
            // 細分種別（#1873）は持たない。Dropbox のパスコピーは `VirtualPath` が保持している
            // webUrl をそのまま出すので、種別で綴りが変わらない。
            subkind: None,
        }
    }
}

/// Dropbox path_display ("/Work/Projects/file.txt") を Web URL に変換する。
/// 各セグメントを URL エンコードする。
pub fn path_display_to_url(path_display: &str) -> String {
    let encoded = path_display
        .trim_start_matches('/')
        .split('/')
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if encoded.is_empty() {
        DROPBOX_HOME_URL.to_string()
    } else {
        format!("{}/{}", DROPBOX_HOME_URL, encoded)
    }
}

/// ファイルの項目 URL（`…/home/A/B/c.xlsx`）を、Dropbox Web がプレビューを開く形
/// （`…/home/A/B?preview=c.xlsx`）へ整える（#858）。
///
/// Dropbox Web はフォルダーを表示して中の 1 件をプレビューする作りで、`/home/{親}` +
/// `?preview={ファイル名}` がその deep link。項目 URL の各セグメントは
/// [`path_display_to_url`] でパーセントエンコード済みなので、クエリ値としてもそのまま使える。
pub fn file_preview_url(item_url: &str) -> String {
    // Windows の PathBuf::join が "\" を挿入することがあるため "/" に正規化する。
    let item_url = item_url.replace('\\', "/");
    match item_url.rsplit_once('/') {
        // ルート直下のファイルでは親が `https://www.dropbox.com/home` そのものになる。
        Some((parent, name)) if !name.is_empty() && parent.starts_with(DROPBOX_HOME_URL) => {
            format!("{}?preview={}", parent, name)
        }
        _ => item_url,
    }
}

/// Dropbox Web URL から Dropbox API パスを取得する。
/// "https://www.dropbox.com/home/Work/Projects" → "/Work/Projects"
/// "https://www.dropbox.com/home" → ""
///
/// # 剥がせなかったら握り潰さずにエラーにする（#1800）
///
/// 以前は `strip_prefix(DROPBOX_HOME_URL).unwrap_or("")` で、**「ルートである」と「前置が
/// 違って剥がせなかった」を同じ空文字列へ畳んでいた**。空文字列は Dropbox API のルート指定
/// そのものなので、`/home` 配下でない URL（共有リンク `…/scl/fi/…` など）を渡すと
/// `files/list_folder` が**アカウントのルート**を列挙し、共有リンクを開いたつもりの利用者に
/// 警告なしでアカウントのルートを見せていた（実機で対照ビルドと突き合わせて確認）。
///
/// 入口（[`VirtualPath::from_string`](crate::domain::virtual_path::VirtualPath::from_string)）が `/home`
/// 配下だけを `VirtualPath::Dropbox` にするようになったので、ここへ非 `/home` が届く経路は
/// もう無い。それでも `Result` にするのは、**同じ握り潰しを二度と作らない**ため——
/// 呼び出し側に判別する材料が無いことが欠陥の根だった。
pub fn url_to_api_path(url: &str) -> Result<String, AppError> {
    // Windows の PathBuf::join が "\" を挿入することがあるため "/" に正規化する
    let normalized = url.replace('\\', "/");
    let path_part = normalized
        .strip_prefix(DROPBOX_HOME_URL)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .ok_or_else(|| AppError::UnsupportedUrl(url.to_string()))?;
    Ok(urlencoding::decode(path_part)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| path_part.to_string()))
}

fn parse_dropbox_time(s: &str) -> Option<SystemTime> {
    use chrono::DateTime;
    let dt = DateTime::parse_from_rfc3339(s).ok()?;
    let secs = dt.timestamp();
    let nanos = dt.timestamp_subsec_nanos();
    if secs >= 0 {
        Some(UNIX_EPOCH + Duration::new(secs as u64, nanos))
    } else {
        None
    }
}
