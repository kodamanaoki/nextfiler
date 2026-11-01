//! Calling convention for paths at the connection file system boundary (#963).
//!
//! The implementations of connection file systems (WebDAV / FTP / SFTP) each have, at their
//! boundary, a small function that takes a [`std::path::Path`] and converts it into an absolute
//! path string on the server (`to_server_path` / `to_remote_path`). What may be passed to it is
//! **a server absolute path derived from [`VirtualPath::fs_boundary_path()`]** (`/dav/docs`), not a
//! canonical URL (`webdav://user@host:port/dav/docs`).
//!
//! # Why an assertion is needed — it actually caused an incident (#870)
//!
//! A controller was passing [`VirtualPath::to_path_buf()`] (which returns the canonical URL for
//! connection file systems) to the file system, so the following was sent to the server:
//!
//! ```text
//! "MKCOL /webdav://alice@localhost:8080/gui-crud-29788/" depth=0 -> 409 Conflict
//! ```
//!
//! Every conversion function at the boundary only normalizes the separators to `/` and tidies the
//! beginning, so even when handed a URL it **turns into a plausible-looking server path**. As a
//! result the symptom surfaced only as a 409 from the server, and the access log was needed to
//! pinpoint the cause as a path mix-up in the controller layer. The controller side has already
//! moved to [`VirtualPath::fs_boundary_path()`] in #957, but the room for a recurrence remains
//! whenever the places that call file system operations increase, so the boundary side detects it
//! and raises an alarm too.
//!
//! [`VirtualPath::fs_boundary_path()`]: crate::domain::virtual_path::VirtualPath::fs_boundary_path
//! [`VirtualPath::to_path_buf()`]: crate::domain::virtual_path::VirtualPath::to_path_buf

/// Checks whether a scheme (`://`) has crept into `raw`, which is supposed to be a server path.
///
/// If one has, the caller mixed up the path, so during development and tests it fails with
/// `debug_assert!` so that it is noticed at once, and in release it leaves a [`log::warn!`] and
/// continues (the cause can be traced, unlike a silent 409). `fs_label` is an identifier such as
/// `"WebDAV"` / `"FTP"` / `"SFTP"`.
///
/// `#[track_caller]` is attached, so the panic location points at the caller's conversion function
/// rather than at this function.
#[track_caller]
pub(crate) fn debug_assert_server_path(fs_label: &str, raw: &str) {
    debug_assert!(
        !raw.contains("://"),
        "a canonical URL was passed to the {fs_label} FS (use fs_boundary_path()): {raw}"
    );
    if raw.contains("://") {
        log::warn!("{fs_label} FS received a URL instead of a server path: {raw}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_server_absolute_paths() {
        // Nothing happens with correct input (no panic).
        debug_assert_server_path("WebDAV", "/dav/docs");
        debug_assert_server_path("FTP", "/pub/example/readme.txt");
        debug_assert_server_path("SFTP", "/upload/日本語.txt");
        debug_assert_server_path("SFTP", "/");
        debug_assert_server_path("FTP", "");
    }

    /// A server path whose name merely contains `:` is not a violation (only the `://` sequence
    /// is looked at).
    #[test]
    fn colon_alone_is_not_a_violation() {
        debug_assert_server_path("SFTP", "/upload/12:34:56.log");
        debug_assert_server_path("FTP", "/pub/a:b");
    }

    /// A violation (a canonical URL) panics in a debug build. In release it only emits
    /// `log::warn!` and continues, so this check is done only under `debug_assertions`.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a canonical URL was passed")]
    fn rejects_canonical_url() {
        debug_assert_server_path("WebDAV", "webdav://alice@localhost:8080/gui-crud");
    }
}
