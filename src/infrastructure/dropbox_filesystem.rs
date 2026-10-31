//! Dropbox cloud file system.
//!
//! Provided as a type ([`DropboxFileSystem`]) that plugs [`DropboxProvider`] into the generic
//! [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem).
//! Dropbox is hierarchical path-based (`https://www.dropbox.com/home/...` is converted to an API
//! path), and delete/copy/move are count-based sequential loops. The provider brings in only the
//! per-item API calls and a little policy (the duplicate destination derived from `src.parent()`
//! and the progress display name derived from `file_name()`); the generic side owns the common
//! body.

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

mod folder_trash;
pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
mod tests;

pub const API_BASE_URL: &str = "https://api.dropboxapi.com/2";
pub const CONTENT_BASE_URL: &str = "https://content.dropboxapi.com/2";

/// The generic file system type for Dropbox. A type alias that keeps the existing calls
/// (`DropboxFileSystem::new(auth)`) working unchanged.
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;

/// The provider that implements what is specific to Dropbox. The API base URL is held by the
/// generic side's `base_url`, so this holds only the additional base URL of the content API
/// (upload/download).
pub struct DropboxProvider {
    pub(super) content_base_url: String,
}

/// Converts JSON into an ASCII-safe string for the `Dropbox-API-Arg` header.
///
/// reqwest's `HeaderValue` does not allow non-ASCII bytes, so passing `arg.to_string()` as is
/// makes header construction fail for a Dropbox path that contains Japanese or the like.
/// The Dropbox Content API accepts, when JSON is carried in an HTTP header, a form in which
/// non-ASCII characters are escaped as `\uXXXX` (a surrogate pair outside the BMP), so the value
/// is converted to that.
pub(super) fn header_safe_json(value: &serde_json::Value) -> String {
    let json = value.to_string();
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", unit));
            }
        }
    }
    out
}
