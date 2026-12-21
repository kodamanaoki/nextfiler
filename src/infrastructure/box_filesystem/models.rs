use crate::domain::cloud_web_url::BoxItemKind;
use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::SystemTime;

/// The ID of Box's root folder.
pub const ROOT_ID: &str = "0";

/// The `type` field value that denotes the folder kind in Box.
pub const FOLDER_TYPE: &str = "folder";
/// The `type` field value that denotes the bookmark kind in Box (#1858 / #1859).
pub const WEB_LINK_TYPE: &str = "web_link";

/// The Box item resource returned by `GET /folders/{id}/items` and `GET /files|folders/{id}`.
#[derive(Deserialize, Debug, Clone)]
pub struct BoxEntry {
    /// `"file"` / `"folder"` / `"web_link"`
    #[serde(rename = "type", default)]
    pub entry_type: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The size in bytes. Defaults to 0 because it can be omitted for folders and some kinds.
    #[serde(default)]
    pub size: u64,
    /// **The server-side last-update time**. RFC 3339 (with a time zone offset).
    ///
    /// It is not read as the modified time (#1847). The client cannot specify it, and every
    /// `PUT /files/{id}` — even a mere rename — advances it to the current time. What is read is
    /// [`content_modified_at`](Self::content_modified_at); this one is used only as the fallback
    /// for a `web_link`, which lacks that field.
    #[serde(default)]
    pub modified_at: Option<String>,
    /// **The modified time (#1847)**. RFC 3339 (with a time zone offset). Returned only when
    /// `content_modified_at` is included in the `fields=` of the request.
    ///
    /// This is also what the Box Web UI shows as "Modified" (measurement 2026-08-24: confirmed
    /// with a real file whose value was 2 weeks apart from `modified_at`); the client can specify
    /// it with `PUT`, a copy inherits the original value automatically, and it is kept across a
    /// rename or move.
    ///
    /// **A `web_link` (a Box bookmark) does not have this field** (measurement 2026-08-24: it does
    /// not appear in the response). It is mixed into listings, and
    /// [`to_file_item`](BoxEntry::to_file_item) passes everything but a folder as a `File`, so the
    /// fallback to [`modified_at`](Self::modified_at) is an arm that is reached — dropping it
    /// leaves the modified time of a web_link blank.
    #[serde(default)]
    pub content_modified_at: Option<String>,
    /// The creation time (#1748). RFC 3339 (with a time zone offset). Returned only when
    /// `created_at` is included in the `fields=` of the request.
    ///
    /// **Not `content_created_at`.** Even now that the modified time has moved to
    /// `content_modified_at` (#1847), the creation time stays with this one. The reason changed,
    /// so it is written down — **for a folder, `content_created_at` moves in step with
    /// `content_modified_at`** (measurement 2026-08-24: sending only `content_modified_at` to
    /// `PUT /folders/{id}` made `content_created_at` the same value too). If the reading side of
    /// the creation time were also moved there, the declaration of
    /// [`TimestampSupport::ModifiedOnly`](crate::domain::file_system::TimestampSupport::ModifiedOnly)
    /// that "only the modified time can be changed" would split from the behavior for folders.
    #[serde(default)]
    pub created_at: Option<String>,
    /// The chain of ancestors from the root to the parent of this item. Filled in only when
    /// `fields=path_collection` is requested.
    ///
    /// Used for the location of a search result (the "Location" column of #1301) and for ancestor
    /// completion of a single-segment path (`resolve_virtual_path`, #1778). **It does not hold the
    /// single direct-parent level (`parent`)** — the completion can be used for a location only
    /// once it is complete up to the root, so a field returning just one level was only material
    /// for building an absolute path that starts midway.
    #[serde(default)]
    pub path_collection: Option<BoxPathCollection>,
}

/// `path_collection`. `entries` run in order from the root (the last is the direct parent).
#[derive(Deserialize, Debug, Clone)]
pub struct BoxPathCollection {
    #[serde(default)]
    pub entries: Vec<BoxParent>,
}

/// The reference to the parent folder of a Box item.
#[derive(Deserialize, Debug, Clone)]
pub struct BoxParent {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// The response of `GET /folders/{id}/items` (offset/limit pagination).
#[derive(Deserialize, Debug)]
pub struct BoxFolderItems {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub limit: u64,
}

/// The response of `GET /2.0/search` (#1301). The shape is the same offset/limit pagination as
/// `/folders/{id}/items`, but `entries` holds items of arbitrary depth.
#[derive(Deserialize, Debug)]
pub struct BoxSearchResults {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
    #[serde(default)]
    pub total_count: u64,
    #[serde(default)]
    pub offset: u64,
}

/// The response of a simple upload (`POST /files/content` / `/files/{id}/content`).
/// The created or updated file is returned as one item in `entries`.
#[derive(Deserialize, Debug)]
pub struct BoxUploadResult {
    #[serde(default)]
    pub entries: Vec<BoxEntry>,
}

/// The response of `POST /files/{id}/upload_sessions` (a chunked upload session).
#[derive(Deserialize, Debug)]
pub struct BoxUploadSession {
    /// The session ID.
    pub id: String,
    /// The number of bytes per part (must be honored strictly except for the last part).
    pub part_size: u64,
    /// The actual URLs for the part PUT / commit that Box assigned.
    /// The upload host can change by region and so on, so always use these instead of
    /// building the URLs yourself.
    pub session_endpoints: BoxUploadSessionEndpoints,
}

/// The endpoint URLs for the part PUT / commit of an upload session.
#[derive(Deserialize, Debug)]
pub struct BoxUploadSessionEndpoints {
    pub upload_part: String,
    pub commit: String,
}

/// Converts an RFC 3339 date-time returned by Box into a [`SystemTime`].
///
/// The modified time and the creation time go through **the same single function**. If only one
/// of them were written differently, a mix-up of the spelling would go unnoticed because the
/// shape of the value is the same (#1748).
///
/// A date before 1970 is kept (#3457): it used to become 1970-01-01, so after a 1960 time was set,
/// Undo of the next change took 1970 as the old value and wrote it over 1960. A date a
/// `SystemTime` cannot hold (before 1601) is no date.
fn parse_box_time(text: Option<&str>) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    crate::infrastructure::filetime_utils::datetime_to_system_time(&dt)
}

impl BoxEntry {
    pub fn is_folder(&self) -> bool {
        self.entry_type == FOLDER_TYPE
    }

    /// The subkind that is lost when rounding to the two values of `FileType` (#1873). The only
    /// place that reads whether the `type` of the response is `web_link`.
    ///
    /// An unknown `type` is `None`. This is **to match the default of
    /// [`to_file_item`](Self::to_file_item)** — that one also makes everything but a folder a
    /// `File`, so the URL of an item listed as a "file" becomes a file URL, and the two spellings
    /// work with the same default.
    /// (It is not decided by which spelling is "better". In the measurement of 2026-08-26 for
    /// #1859, `/web_link/{id of a file}` and `/file/{id of a web_link}` both gave the same 404
    /// page, so there was no difference between the spellings that missed.)
    pub fn subkind(&self) -> Option<ItemSubkind> {
        (self.entry_type == WEB_LINK_TYPE).then_some(ItemSubkind::Bookmark)
    }

    /// The kind that decides the URL route of Box Web (#1859).
    ///
    /// **Built from the same two materials that [`to_file_item`](Self::to_file_item) carries**
    /// (#1873). The execution route (`browser_url`) goes through here and path copy goes through
    /// the `FileItem` side, but the mapping is the single [`BoxItemKind::from_item`], so **the two
    /// routes never split into different spellings**.
    pub fn web_url_kind(&self) -> BoxItemKind {
        BoxItemKind::from_item(self.is_folder(), self.subkind())
    }

    pub fn to_file_item(&self) -> FileItem {
        let file_type = if self.is_folder() {
            FileType::Directory
        } else {
            FileType::File
        };
        // The modified time is `content_modified_at` (#1847). A `web_link` does not have it, so
        // it falls to `modified_at` (see the doc of the field).
        let last_modified = parse_box_time(
            self.content_modified_at
                .as_deref()
                .or(self.modified_at.as_deref()),
        );
        let created = parse_box_time(self.created_at.as_deref());
        FileItem {
            name: self.name.clone(),
            path: PathBuf::from(format!("box://{}", self.id)),
            file_type,
            size: self.size,
            last_modified,
            created,
            attributes: 0,
            reparse_tag: 0,
            // The location (#1303) is known only to the side that enumerates recursively. Always
            // None in an ordinary listing.
            relative_dir: None,
            // Carry the `web_link` that `file_type` rounds to `File` separately, as a kind
            // (#1873). If this does not reach the presentation layer, path copy emits `/file/{id}`.
            subkind: self.subkind(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A date before 1970 reads back as that date, not 1970-01-01 (#3457), and one before 1601
    /// is no date rather than a panic.
    #[test]
    fn a_date_before_1970_is_kept() {
        let e: BoxEntry = serde_json::from_str(
            r#"{"type":"file","id":"7","name":"old","content_modified_at":"1960-01-01T12:00:00Z","created_at":"0001-01-01T00:00:00Z"}"#,
        )
        .expect("BoxEntry should deserialize");
        let item = e.to_file_item();
        assert_eq!(
            item.last_modified,
            Some(SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(315_576_000))
        );
        assert_eq!(item.created, None);
    }

    fn entry(entry_type: &str) -> BoxEntry {
        serde_json::from_str(&format!(
            r#"{{"type":"{entry_type}","id":"7","name":"probe"}}"#
        ))
        .expect("BoxEntry should deserialize")
    }

    /// The execution route (`web_url_kind`) and path copy (`FileItem::subkind`) are **built from
    /// the same material** (#1873). If it went back to the shape of #1859, where only one of them
    /// was fixed, somewhere in this table would split.
    #[test]
    fn url_kind_and_subkind_agree_for_every_type() {
        for (entry_type, kind, subkind) in [
            ("file", BoxItemKind::File, None),
            ("folder", BoxItemKind::Folder, None),
            (
                WEB_LINK_TYPE,
                BoxItemKind::WebLink,
                Some(ItemSubkind::Bookmark),
            ),
        ] {
            let e = entry(entry_type);
            assert_eq!(e.web_url_kind(), kind, "URL route of {entry_type}");
            assert_eq!(e.subkind(), subkind, "subkind of {entry_type}");
            assert_eq!(
                e.to_file_item().subkind,
                subkind,
                "{entry_type} should carry the same value onto the FileItem"
            );
        }
    }

    /// An unknown `type` is treated as a "file", matching the default of `to_file_item` (anything
    /// but a folder is a `File`). It is not given a subkind either — sending something that may or
    /// may not be a `web_link` to `/web_link/` would go out of our way to produce the 404 that was
    /// confirmed by measurement (#1859).
    #[test]
    fn an_unknown_type_stays_a_plain_file() {
        let e = entry("something-new");
        assert_eq!(e.subkind(), None);
        assert_eq!(e.web_url_kind(), BoxItemKind::File);
        assert_eq!(e.to_file_item().file_type, FileType::File);
    }
}
