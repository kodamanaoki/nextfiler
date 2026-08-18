use crate::domain::file_system::{FileItem, FileType};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

/// Google Drive のルートフォルダー ID。
pub const ROOT_ID: &str = "root";

/// `files.list` / `files.get` で返される Drive ファイルリソース
#[derive(Deserialize, Debug, Clone)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// サイズは文字列で返される。Google ドキュメント等 native 形式は size フィールドが存在しない。
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size: u64,
    #[serde(rename = "modifiedTime", default)]
    pub modified_time: Option<String>,
    /// 作成日時（#1748）。`fields=` に `createdTime` を含めて要求したときだけ返る。
    #[serde(rename = "createdTime", default)]
    pub created_time: Option<String>,
    #[serde(default)]
    pub parents: Vec<String>,
    /// ブラウザーで開くための URL（#858）。`fields` に含めて要求したときだけ返る。
    #[serde(rename = "webViewLink", default)]
    pub web_view_link: Option<String>,
}

fn deserialize_size<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(deserializer)?;
    Ok(s.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// `files.list` のレスポンスラッパー
#[derive(Deserialize, Debug)]
pub struct FileListResponse {
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: Option<String>,
}

/// Drive が返す RFC 3339 の日時を [`SystemTime`] へ変換する。
///
/// 更新日時と作成日時で**同じ 1 つの関数**を通す。片方だけ別の書き方をすると、綴りを
/// 取り違えても値の形が同じで気付けない（#1748）。
fn parse_drive_time(text: Option<&str>) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    Some(
        SystemTime::UNIX_EPOCH
            + std::time::Duration::new(dt.timestamp().max(0) as u64, dt.timestamp_subsec_nanos()),
    )
}

impl DriveFile {
    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.mime_type == FOLDER_MIME {
            FileType::Directory
        } else {
            FileType::File
        };
        let last_modified = parse_drive_time(self.modified_time.as_deref());
        let created = parse_drive_time(self.created_time.as_deref());
        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(format!("gdrive://{}", self.id)),
            file_type,
            size: self.size,
            last_modified,
            created,
            attributes: 0,
            // 所在（#1303）は再帰列挙する側だけが知る。通常の一覧では常に None。
            relative_dir: None,
        }
    }
}
