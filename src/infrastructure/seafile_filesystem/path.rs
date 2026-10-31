//! Mutual conversion between the FS boundary path `/<repo_id>/<path inside the library>` and
//! Seafile's (repo_id, path) (#2537).
//!
//! It holds only pure conversions that do not depend on HTTP. A library is addressed by **repo_id**
//! rather than by name because libraries with the same name can be listed side by side
//! (measurement). A path inside a library is in the absolute form `/a/b` (the root is `/`).

use crate::domain::error::AppError;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use std::path::Path;

/// The result of splitting an FS boundary path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeafileLocation {
    /// `/` = the library list.
    Root,
    /// `/<repo_id>` = the library itself (shown as a folder).
    Library { repo_id: String },
    /// `/<repo_id>/<path>` = one item inside a library. `path` is in the absolute form `/a/b`.
    Item { repo_id: String, path: String },
}

impl SeafileLocation {
    /// The repo_id (`None` for the root).
    pub fn repo_id(&self) -> Option<&str> {
        match self {
            Self::Root => None,
            Self::Library { repo_id } | Self::Item { repo_id, .. } => Some(repo_id),
        }
    }

    /// The path inside the library (`/` for the root and for the library itself).
    pub fn inner_path(&self) -> &str {
        match self {
            Self::Root | Self::Library { .. } => "/",
            Self::Item { path, .. } => path,
        }
    }
}

/// Splits an FS boundary path (`/<repo_id>/a/b`) into a [`SeafileLocation`].
///
/// What is passed is a **path derived from `VirtualPath::fs_boundary_path()`**, not a canonical URL
/// (`seafile://user@host/…`). A violation of the convention is flagged by
/// [`debug_assert_server_path`].
pub fn parse_location(path: &Path) -> SeafileLocation {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("Seafile", &raw);
    parse_location_str(&raw)
}

/// The string version (for tests and internal use).
pub fn parse_location_str(raw: &str) -> SeafileLocation {
    let trimmed = raw.trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return SeafileLocation::Root;
    }
    match trimmed.split_once('/') {
        Some((repo_id, rest)) if !rest.is_empty() => SeafileLocation::Item {
            repo_id: repo_id.to_string(),
            path: format!("/{rest}"),
        },
        Some((repo_id, _)) => SeafileLocation::Library {
            repo_id: repo_id.to_string(),
        },
        None => SeafileLocation::Library {
            repo_id: trimmed.to_string(),
        },
    }
}

/// Builds an FS boundary path from (repo_id, path inside the library). If the path is `/` or empty
/// it is the library itself.
pub fn to_fs_path(repo_id: &str, inner_path: &str) -> String {
    let inner = inner_path.trim_matches('/');
    if inner.is_empty() {
        format!("/{repo_id}")
    } else {
        format!("/{repo_id}/{inner}")
    }
}

/// Appends the child's name under the parent's path inside the library. If the parent is `/` or
/// empty it is directly under the library.
pub fn join_inner(parent_inner: &str, name: &str) -> String {
    let parent = parent_inner.trim_end_matches('/');
    format!("{parent}/{name}")
}

/// Splits a path inside a library into (parent, name). `/a/b` → (`/a`, `b`), `/b` → (`/`, `b`).
/// `/` (the library itself) is (`/`, empty).
pub fn parent_and_name(inner: &str) -> (String, String) {
    let trimmed = inner.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some(("", name)) => ("/".to_string(), name.to_string()),
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => ("/".to_string(), trimmed.to_string()),
    }
}

/// Rejects operations that only make sense directly under the library (the root).
///
/// Creating, deleting, renaming or transferring directly under the root would become an operation
/// on the **library itself** (outside the scope of this Issue), so they are stopped up front with
/// an error whose reason is clear rather than with a raw API error.
pub fn reject_library_level(operation: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "{operation}: creating, deleting, renaming or transferring libraries is not \
             supported; manage libraries in the Seafile web interface"
        ),
    ))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;
