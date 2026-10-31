use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::DROPBOX_HOME_URL;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Deserialize, Debug)]
pub struct DropboxEntry {
    // The response of POST /2/files/upload (a bare FileMetadata) does not contain ".tag".
    // It is attached only to union responses such as list_folder, so it is made default to accept
    // both. When it is an empty string, to_file_item treats it as a File (the tag == "folder"
    // check).
    #[serde(rename = ".tag", default)]
    pub tag: String,
    pub name: String,
    pub path_display: Option<String>,
    #[serde(default)]
    pub size: u64,
    pub server_modified: Option<String>,
}

/// The response of `sharing/get_shared_link_metadata` (#1806).
///
/// # Whether `path_lower` is present is the only material that separates the two routes
///
/// Dropbox's specification is "`path_lower` is returned only when the link target is **in the
/// authenticated user's Dropbox and the creator of the link is that user**". So this field being
/// absent is itself the determination of "someone else's sharing link = it has no place in my own
/// path space".
///
/// # `path_lower` must not be used as the item URL as is
///
/// As the name says it is a **lowercased** path, so `…/home/my work` is a **different value**
/// from the `…/home/My Work` that ordinary navigation produces. Tab merging (#1712), history
/// de-duplication and the match against the current path all look at value equality, so they all
/// miss. The case-preserving spelling is obtained by passing `id` to `files/get_metadata` and
/// fetching `path_display` again.
#[derive(Deserialize)]
pub struct SharedLinkMetadata {
    /// The stable ID of the item (`id:abc123`). It can be passed as is to the `path` of
    /// `files/get_metadata`.
    pub id: Option<String>,
    pub path_lower: Option<String>,
}

/// The parent (`/A/B`) of `path_display` (`/A/B/c.txt`). Directly under the root it is the empty
/// string = the root (#1806).
pub fn parent_display_path(path_display: &str) -> &str {
    match path_display.rfind('/') {
        Some(pos) => &path_display[..pos],
        None => "",
    }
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

/// The response of `files/search_v2` / `files/search/continue_v2` (#1301).
///
/// `cursor` is meaningful only when `has_more` is true.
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

/// The `MetadataV2` union. Only when `.tag` is `metadata` does it hold the actual item (`deleted`
/// and the like do not).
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
            // The creation time (#1500) is not supplied. Dropbox's metadata has no field that
            // corresponds to a "creation time" (`client_modified` is the client-side modified
            // time, not the creation time).
            created: None,
            attributes: 0,
            reparse_tag: 0,
            // The location (#1303) is known only to the side that enumerates recursively. Always
            // None in an ordinary listing.
            relative_dir: None,
            // No subkind (#1873). Path copy for Dropbox emits the webUrl held by `VirtualPath` as
            // is, so the spelling does not change by kind.
            subkind: None,
        }
    }
}

/// Converts a Dropbox path_display ("/Work/Projects/file.txt") into a Web URL.
/// Each segment is URL-encoded.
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

/// Shapes the item URL of a file (`…/home/A/B/c.xlsx`) into the form in which Dropbox Web opens a
/// preview (`…/home/A/B?preview=c.xlsx`) (#858).
///
/// Dropbox Web is built to display a folder and preview one item in it, and `/home/{parent}` +
/// `?preview={file name}` is that deep link. Each segment of the item URL is already
/// percent-encoded by [`path_display_to_url`], so it can be used as is as the query value too.
pub fn file_preview_url(item_url: &str) -> String {
    // Windows' PathBuf::join may insert "\", so normalize to "/".
    let item_url = item_url.replace('\\', "/");
    match item_url.rsplit_once('/') {
        // For a file directly under the root, the parent is `https://www.dropbox.com/home` itself.
        Some((parent, name)) if !name.is_empty() && parent.starts_with(DROPBOX_HOME_URL) => {
            format!("{}?preview={}", parent, name)
        }
        _ => item_url,
    }
}

/// Gets the Dropbox API path from a Dropbox Web URL.
/// "https://www.dropbox.com/home/Work/Projects" → "/Work/Projects"
/// "https://www.dropbox.com/home" → ""
///
/// # If the prefix cannot be stripped, return an error instead of swallowing it (#1800)
///
/// It used to be `strip_prefix(DROPBOX_HOME_URL).unwrap_or("")`, which **folded "it is the root"
/// and "the prefix differed so it could not be stripped" into the same empty string**. The empty
/// string is itself the Dropbox API's way of specifying the root, so passing a URL that is not
/// under `/home` (a sharing link such as `…/scl/fi/…`) made `files/list_folder` enumerate **the
/// account root**, showing the account root without a warning to a user who thought they had
/// opened a sharing link (confirmed by comparing against a control build in-app).
///
/// The only non-`/home` form the entry point
/// ([`VirtualPath::from_string`](crate::domain::virtual_path::VirtualPath::from_string)) accepts
/// is a sharing link (#1806), and at the entry point of the enumeration
/// [`CloudProvider::resolve_sharing_url`](crate::infrastructure::rest_cloud_filesystem::CloudProvider::resolve_sharing_url)
/// replaces it with a canonical path before it comes here. So the only spellings that reach here
/// are under `/home` — the sole exception is a **verb that does not go through the resolution**
/// (`get_metadata` / `delete` / `copy` aimed directly at a sharing link), and then this `Result`
/// surfaces as an error instead of being swallowed. It is a `Result` so that **the same
/// swallowing is never created again** — the root of the defect was that the caller had no
/// material to tell the two apart.
pub fn url_to_api_path(url: &str) -> Result<String, AppError> {
    // Windows' PathBuf::join may insert "\", so normalize to "/"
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
