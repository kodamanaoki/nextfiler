//! Mutual conversion between the FS boundary path `/bucket/key` and S3's (bucket, key) (#407).
//!
//! It holds only pure conversions that do not depend on HTTP (they can be unit-tested without a
//! network).
//!
//! # S3 has no directories
//!
//! The S3 key space is flat, and `photos/2026/a.jpg` is **one key**, not a hierarchy. NextFiler
//! makes it look like an ordinary hierarchy by showing the `CommonPrefixes` returned when
//! `delimiter=/` is passed to `ListObjectsV2` as folders.
//!
//! So there are two kinds of "folder":
//!
//! - **Explicit folder** — a 0-byte object named `photos/` (the marker that the AWS console and
//!   many clients put for "create folder").
//! - **Implicit folder** — one that has no marker but appears in `CommonPrefixes` because
//!   `photos/a.jpg` exists.
//!
//! Both are treated as the same folder. The marker is **hidden** in listings (because it would
//! otherwise appear as its own content).

use crate::domain::error::AppError;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use std::path::Path;

/// The result of decomposing an FS boundary path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum S3Location {
    /// `/` = the bucket list.
    Root,
    /// `/bucket` = the bucket itself (shown as a folder).
    Bucket { bucket: String },
    /// `/bucket/key` = one item inside a bucket.
    Object { bucket: String, key: String },
}

impl S3Location {
    /// The bucket name (`None` for the root).
    pub fn bucket(&self) -> Option<&str> {
        match self {
            Self::Root => None,
            Self::Bucket { bucket } | Self::Object { bucket, .. } => Some(bucket),
        }
    }

    /// The key (an empty string for the root or a bucket).
    pub fn key(&self) -> &str {
        match self {
            Self::Root | Self::Bucket { .. } => "",
            Self::Object { key, .. } => key,
        }
    }

    /// The listing prefix when this location is **viewed as a folder**.
    ///
    /// Empty directly under a bucket, `photos/` for `/b/photos`. The trailing `/` is required in
    /// order to take "only what is directly under" in combination with `delimiter=/`.
    pub fn listing_prefix(&self) -> String {
        match self {
            Self::Root | Self::Bucket { .. } => String::new(),
            Self::Object { key, .. } => format!("{}/", key.trim_end_matches('/')),
        }
    }

    /// The display name (empty for the root, the bucket name for a bucket, the last segment of the
    /// key for an object).
    pub fn display_name(&self) -> String {
        match self {
            Self::Root => String::new(),
            Self::Bucket { bucket } => bucket.clone(),
            Self::Object { key, .. } => key_base_name(key),
        }
    }
}

/// Decomposes an FS boundary path (`/bucket/key`) into an [`S3Location`].
///
/// # Calling convention
///
/// What is passed is **a path derived from `VirtualPath::fs_boundary_path()`**
/// (`/my-bucket/reports/a.txt`), not the canonical URL (`s3://AKIA…@host:443/my-bucket/…`). As
/// with WebDAV's `to_server_path`, a violation of the convention trips
/// [`debug_assert_server_path`] (because even if a URL were passed, it would turn into a
/// "plausible-looking path" and break silently).
pub fn parse_location(path: &Path) -> S3Location {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("S3", &raw);
    parse_location_str(&raw)
}

/// The string version (for tests and internal use).
pub fn parse_location_str(raw: &str) -> S3Location {
    let trimmed = raw.trim_start_matches('/');
    // A trailing `/` only means "pointed at it as a folder", so drop it (it does not become part of
    // the key).
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        return S3Location::Root;
    }
    match trimmed.split_once('/') {
        Some((bucket, key)) if !key.is_empty() => S3Location::Object {
            bucket: bucket.to_string(),
            key: key.to_string(),
        },
        // A case where only the separator remains, like `/bucket/`, is also the bucket itself.
        Some((bucket, _)) => S3Location::Bucket {
            bucket: bucket.to_string(),
        },
        None => S3Location::Bucket {
            bucket: trimmed.to_string(),
        },
    }
}

/// Builds the FS boundary path from (bucket, key). If the key is empty, it is the bucket itself.
pub fn to_fs_path(bucket: &str, key: &str) -> String {
    if key.is_empty() {
        format!("/{bucket}")
    } else {
        format!("/{}/{}", bucket, key.trim_end_matches('/'))
    }
}

/// The last segment of the key (the display name). A trailing `/` (a folder marker) is ignored.
pub fn key_base_name(key: &str) -> String {
    key.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Extracts the display name (`2026`) from a `CommonPrefixes` prefix (`photos/2026/`).
pub fn prefix_display_name(prefix: &str) -> String {
    key_base_name(prefix)
}

/// Appends a child's name under the parent key. If the parent is empty, it is directly under the
/// bucket.
pub fn join_key(parent_key: &str, name: &str) -> String {
    let parent = parent_key.trim_end_matches('/');
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Rejects an operation that is allowed only directly under a bucket (creating or deleting buckets
/// is out of scope for this Issue).
///
/// A creation / deletion directly under the root would mean **creating / deleting a bucket**, so
/// it is stopped up front with an error whose reason is clear instead of a raw API error.
pub fn reject_bucket_level(operation: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "{operation}: creating or deleting buckets is not supported; \
             use the AWS console or CLI to manage buckets"
        ),
    ))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
