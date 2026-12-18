use crate::domain::file_system::{FileItem, FileType};
use crate::infrastructure::filetime_utils::unix_to_system_time;
use serde::{Deserialize, Deserializer};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The pCloud root folder ID (including the kind prefix; `folderid=0`).
pub const ROOT_ID: &str = "d0";
/// The display name of the root that the app shows. The root name pCloud returns is `"/"`, so this
/// aligns them.
pub const ROOT_DISPLAY_NAME: &str = "pCloud";
/// The scheme prefix of `FileItem.path`.
pub const SCHEME: &str = "pcloud://";

/// The kind of an id. Determined by the prefix (`d` / `f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Folder,
    File,
}

/// Extracts the pCloud id (`d123` / `f456`) from the received path.
///
/// The `FileItem.path` of a listed item has the form `pcloud://{id}`, so the scheme is stripped.
/// A bare id that arrives through navigation (`VirtualPath::to_fs_path()`) is returned as is
/// (no-op).
pub fn extract_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(SCHEME).unwrap_or(&s).to_string()
}

/// Splits `d123` / `f456` into the kind and the numeric id. An id with no prefix or a non-numeric
/// id gives `None`.
pub fn parse_id(id: &str) -> Option<(IdKind, u64)> {
    let kind = match id.as_bytes().first()? {
        b'd' => IdKind::Folder,
        b'f' => IdKind::File,
        _ => return None,
    };
    let number = id[1..].parse::<u64>().ok()?;
    Some((kind, number))
}

/// Builds `d123` / `f456` from the kind and the numeric id.
pub fn format_id(kind: IdKind, number: u64) -> String {
    match kind {
        IdKind::Folder => format!("d{number}"),
        IdKind::File => format!("f{number}"),
    }
}

/// Builds `pcloud://{id}` from an id.
pub fn item_path(id: &str) -> PathBuf {
    PathBuf::from(format!("{SCHEME}{id}"))
}

/// Discards the value and gives `None` if it is not a number. Since `timeformat=timestamp` is
/// requested it is normally an integer, but an unexpected spelling must not fail the parsing of the
/// whole listing.
fn lenient_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(v.and_then(|v| v.as_i64()))
}

/// The metadata of one entry that `listfolder` / `stat` returns.
#[derive(Deserialize, Debug, Clone)]
pub struct PCloudEntry {
    /// `"d123"` / `"f456"`.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub isfolder: bool,
    #[serde(default)]
    pub folderid: Option<u64>,
    #[serde(default)]
    pub fileid: Option<u64>,
    /// The root does not have one.
    #[serde(default)]
    pub parentfolderid: Option<u64>,
    /// Size in bytes. Folders do not have one.
    #[serde(default)]
    pub size: Option<u64>,
    /// Modification time (Unix seconds; `timeformat=timestamp`).
    #[serde(default, deserialize_with = "lenient_i64")]
    pub modified: Option<i64>,
    /// Creation time (Unix seconds).
    #[serde(default, deserialize_with = "lenient_i64")]
    pub created: Option<i64>,
    /// The list of children, present only for `listfolder` (**no paging, all entries at once**).
    #[serde(default)]
    pub contents: Option<Vec<PCloudEntry>>,
}

/// The response of `listfolder` / `stat` (when `result == 0`).
#[derive(Deserialize, Debug)]
pub struct MetadataResponse {
    pub metadata: PCloudEntry,
}

/// The response of `uploadfile` (when `result == 0`). `metadata` is an **array** (measurement).
#[derive(Deserialize, Debug)]
pub struct UploadResponse {
    #[serde(default)]
    pub metadata: Vec<PCloudEntry>,
}

/// The response of `getfilelink`. `https://{hosts[0]}{path}` is fetched with GET **without an
/// authentication header**.
#[derive(Deserialize, Debug)]
pub struct FileLink {
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub path: String,
}

fn to_system_time(secs: Option<i64>) -> Option<SystemTime> {
    unix_to_system_time(secs?.max(0), 0)
}

impl PCloudEntry {
    /// The id of this item (including the prefix). Built from `folderid` / `fileid`; if neither is
    /// present, the `id` field.
    pub fn item_id(&self) -> String {
        match (self.isfolder, self.folderid, self.fileid) {
            (true, Some(n), _) => format_id(IdKind::Folder, n),
            (false, _, Some(n)) => format_id(IdKind::File, n),
            _ => self.id.clone(),
        }
    }

    pub fn to_file_item(&self) -> FileItem {
        let id = self.item_id();
        let file_type = if self.isfolder {
            FileType::Directory
        } else {
            FileType::File
        };
        FileItem {
            name: self.name.clone(),
            path: item_path(&id),
            file_type,
            size: if self.isfolder {
                0
            } else {
                self.size.unwrap_or(0)
            },
            last_modified: to_system_time(self.modified),
            created: to_system_time(self.created),
            attributes: 0,
            reparse_tag: 0,
            // The location (#1303) is known only to the side that enumerates recursively. Always
            // None in a normal listing.
            relative_dir: None,
            subkind: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time a `SystemTime` cannot hold is no date, not a panic, and a negative one is still the
    /// epoch (#3415).
    #[test]
    fn time_past_system_time_is_no_date() {
        assert_eq!(to_system_time(Some(99_999_999_999_999)), None);
        assert_eq!(to_system_time(Some(-5)), Some(SystemTime::UNIX_EPOCH));
        assert_eq!(to_system_time(None), None);
    }
}
