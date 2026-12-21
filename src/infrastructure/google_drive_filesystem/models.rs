use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

/// The ID of the Google Drive root folder.
pub const ROOT_ID: &str = "root";

/// The Drive file resource returned by `files.list` / `files.get`.
#[derive(Deserialize, Debug, Clone)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// The size is returned as a string. **A folder has no `size`**, so it falls back to 0.
    ///
    /// **Native formats such as Google Docs also return `size`** (measurement 2026-08-26:
    /// 25403 for a document, 15836 to 33592 for a spreadsheet). The note that used to be here,
    /// "native formats have no size", was wrong (#1868). However, **this value is not the amount of
    /// body bytes** — there are no body bytes to begin with (`?alt=media` returns 403), and it is
    /// an order of magnitude off from the actual byte count that `export` returns (exporting the
    /// same document to docx gives 3,032,344 bytes, about 119 times as much). Do not use this
    /// value from a listing to estimate the download amount.
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size: u64,
    #[serde(rename = "modifiedTime", default)]
    pub modified_time: Option<String>,
    /// The creation time (#1748). It is returned only when `createdTime` is included in `fields=`.
    #[serde(rename = "createdTime", default)]
    pub created_time: Option<String>,
    #[serde(default)]
    pub parents: Vec<String>,
    /// The URL for opening in a browser (#858). It is returned only when requested in `fields`.
    #[serde(rename = "webViewLink", default)]
    pub web_view_link: Option<String>,
    /// The target of a shortcut (#1869). It is returned only when requested in `fields` **and the
    /// item is a shortcut**.
    #[serde(rename = "shortcutDetails", default)]
    pub shortcut_details: Option<ShortcutDetails>,
    /// Whether the item is in the trash (#2165). It is returned only when requested in `fields`
    /// (when not requested, it stays the default `false`). **A descendant whose parent folder was
    /// trashed is also true** — Drive answers with this single flag without distinguishing
    /// "explicitly" from "via the parent".
    #[serde(default)]
    pub trashed: bool,
}

/// The target of a shortcut (`application/vnd.google-apps.shortcut`) (#1869).
///
/// The two inner fields are `Option` because **the whole field is dropped when the target is gone
/// or there is no permission** (the same shape as `content_modified_at` going missing in the
/// `web_link` of #1847). What to answer when a field is missing is up to the reader —
/// [`DriveFile::effective_mime`] falls back to its own mime, and
/// [`DriveFile::shortcut_target_id`] falls back to `None`.
#[derive(Deserialize, Debug, Clone)]
pub struct ShortcutDetails {
    #[serde(rename = "targetId", default)]
    pub target_id: Option<String>,
    #[serde(rename = "targetMimeType", default)]
    pub target_mime_type: Option<String>,
}

fn deserialize_size<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(deserializer)?;
    Ok(s.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// The response wrapper of `files.list`.
#[derive(Deserialize, Debug)]
pub struct FileListResponse {
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: Option<String>,
}

/// Converts the RFC 3339 date-time that Drive returns into a [`SystemTime`].
///
/// The modified time and the creation time go through **the same single function**. If only one of
/// them were written differently, a mix-up of the spelling would go unnoticed because the shape of
/// the value is the same (#1748).
///
/// A date before 1970 is kept (#3457): it used to become 1970-01-01, so after a 1960 time was set,
/// Undo of the next change took 1970 as the old value and wrote it over 1960. A date a
/// `SystemTime` cannot hold (before 1601) is no date.
fn parse_drive_time(text: Option<&str>) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    crate::infrastructure::filetime_utils::datetime_to_system_time(&dt)
}

impl DriveFile {
    /// The mime that decides the kind. **For a shortcut, it is the target's** (#1869).
    ///
    /// The only thing used to decide is whether `shortcutDetails` is present; whether `mimeType` is
    /// `application/vnd.google-apps.shortcut` is not looked at. Drive attaches this field only to
    /// shortcuts, so that would be **a second spelling that returns the same answer**, and breaking
    /// either one would not change the output = a mutation of either passes unnoticed (#1842). The
    /// rule is narrowed down to one.
    ///
    /// When the target is gone or there is no permission, `targetMimeType` is dropped, and then it
    /// falls back to its own mime (= shortcut). A broken link **is listed as a file** — opening it
    /// still cannot descend into it, but that is more correct than pretending to be a folder and
    /// looking like an "empty folder".
    pub fn effective_mime(&self) -> &str {
        self.shortcut_details
            .as_ref()
            .and_then(|d| d.target_mime_type.as_deref())
            .unwrap_or(&self.mime_type)
    }

    /// The target id of a shortcut (#1869). `None` if it is not a shortcut or the target cannot be followed.
    pub fn shortcut_target_id(&self) -> Option<&str> {
        self.shortcut_details
            .as_ref()
            .and_then(|d| d.target_id.as_deref())
    }

    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.effective_mime() == FOLDER_MIME {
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
            reparse_tag: 0,
            // The location (#1303) is known only by the side that enumerates recursively. Always None
            // in a normal listing.
            relative_dir: None,
            // The subkind (#1873) carries the native kind: one that needs export (#1874), or one
            // that cannot be exported (#3066, the icon and the edit refusal). The Web URL
            // (`open?id={id}`) is routed by Google regardless of the kind, so None was fine for the
            // purpose of #1873 (copying a Box path), but **copy and D&D need the kind to decide the
            // destination name** — `gdrive://{id}` is an opaque id that does not contain the mime,
            // and the side that decides the name (`copy_one_item` / collecting descriptors) has
            // only the value the listing carried.
            //
            // What is looked at is [`effective_mime`](Self::effective_mime) — **for a shortcut
            // (#1869), it is the target's kind**. If the target is a Google Doc, both the export
            // format and the destination name are decided by the target's (only the id is looked up
            // again).
            subkind: ItemSubkind::from_google_mime(self.effective_mime()),
        }
    }
}
