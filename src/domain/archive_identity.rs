//! The identity of an archive (#1972).
//!
//! A value that says "which archive". It holds two things separately: the **root** that exists as a
//! physical file, and the **sequence of components** that walks inside it. It is the key that looks
//! up per-archive values (the key #1397).
//!
//! # Why it is split in two: the comparison rules differ (PR#1976 review P1)
//!
//! - **The root is a Windows path.** `C:\Work\a.zip` and `c:\work\A.ZIP` point at the same file, so
//!   they are compared ordinally and case-insensitively (`path_identity::same_path`).
//! - **The components inside are names decided by the archive.** A ZIP entry name is stored in the
//!   archive as a string, and the provider enumerates and searches by exact match. That is, inside
//!   the same `outer.zip`, `secret.zip` and `SECRET.ZIP` can **both exist and be opened
//!   separately**.
//!
//! If they were folded into a single path and compared case-insensitively as a whole, the two would
//! be taken for the same archive, a key put into one would be handed to the provider of the other,
//! and re-entering one would also erase the key of the other. The comparison itself belongs to the
//! [`ArchivePassword`] side (`same_archive_identity`) — this module holds only the value, and
//! `path_identity` lives in infrastructure, so domain cannot touch it.
//!
//! [`ArchivePassword`]: crate::application::archive_password::ArchivePassword
//!
//! # `PartialEq` is not derived
//!
//! `==` would be an exact match of the spelling and would answer that roots differing only in case
//! are different. "Is it the same archive" is decided in one place, `same_archive_identity` (the
//! same trap as #958, missed with `==` on `PathBuf`, is closed by the type).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// A value that says which archive (#1972).
#[derive(Debug, Clone)]
pub struct ArchiveIdentity {
    /// The archive that exists as a physical file. The outermost one even with multi-level nesting.
    root: PathBuf,
    /// The sequence of components that walks inside the root (from outside to inside). Empty when a
    /// physical archive was opened directly.
    inside: Vec<OsString>,
}

impl ArchiveIdentity {
    /// The archive that exists as a physical file itself.
    pub fn physical(root: PathBuf) -> Self {
        Self {
            root,
            inside: Vec::new(),
        }
    }

    /// The archive reached by walking `inside` within `root`. If `inside` is empty it is the same as
    /// [`physical`](Self::physical).
    pub fn nested(root: PathBuf, inside: Vec<OsString>) -> Self {
        Self { root, inside }
    }

    /// The archive that exists as a physical file (the outermost one even with multi-level
    /// nesting).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The sequence of components that walks inside the root (from outside to inside).
    pub fn inside(&self) -> &[OsString] {
        &self.inside
    }

    /// Whether this is the root itself (= not inside an archive).
    pub fn is_physical(&self) -> bool {
        self.inside.is_empty()
    }

    /// The identity one level inside this archive.
    pub fn join(&self, name: &OsStr) -> Self {
        let mut inside = self.inside.clone();
        inside.push(name.to_os_string());
        Self {
            root: self.root.clone(),
            inside,
        }
    }

    /// The name of the archive shown to the user (for dialogs and toasts). **The file name only**;
    /// the full path is not shown (a long path breaks the layout, #1397).
    pub fn display_name(&self) -> String {
        match self.inside.last() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => self
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    /// A path for display that joins the root and the components into one. **Not for lookups** —
    /// once joined, the difference between the comparison rules of the root and the inside is gone
    /// (see the module description).
    pub fn display_path(&self) -> PathBuf {
        let mut path = self.root.clone();
        for name in &self.inside {
            path.push(name);
        }
        path
    }
}
