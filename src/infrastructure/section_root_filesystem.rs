//! A read-only pseudo file system shared by the section pseudo roots (`pinned://` / `tag://` /
//! `drives://` / `cloud://` / `wsl://` / `sync://`).
//!
//! The `FileSystem` implementation of every section is exactly the same; the only differences are
//! three: "its own root path", "the localized name of the heading" and "the logic that supplies the
//! child items directly under its own root". These three are merged into a single parameterized
//! implementation (#664). Each section's `build_*_children` (`drives_root_filesystem` /
//! `cloud_root_filesystem` / `pinned_root_filesystem` etc.) is injected as a closure to supply the
//! children. The wiring to root resolution and tree expansion is handled by the registry of
//! [`section_spec`](crate::application::navigator).
//!
//! Read-only (`as_writable` / `as_compressible` are the default `None`).

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub struct SectionRootFileSystem {
    /// The pseudo path of its own root ("drives://" etc.). The only guard for listing and
    /// existence checks.
    root_path: &'static str,
    /// Returns the localized display name of the heading (used for the tab name and `get_item`).
    display_name: fn() -> String,
    /// Builds the items directly under its own root. The listing source (drives / enabled
    /// services / pins) is specific to each section, so it is received as a closure that captures
    /// the dependencies.
    children: Box<dyn Fn() -> Vec<FileItem> + Send + Sync>,
}

impl SectionRootFileSystem {
    pub fn new(
        root_path: &'static str,
        display_name: fn() -> String,
        children: Box<dyn Fn() -> Vec<FileItem> + Send + Sync>,
    ) -> Self {
        Self {
            root_path,
            display_name,
            children,
        }
    }
}

impl FileSystem for SectionRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // Nothing but its own root can be listed. If a consumer that lists recursively (transfer,
        // external drag) mistakenly follows a child (a real-entity path) through this FS, returning
        // the same list over and over would overflow the stack by infinite recursion, so it is
        // stopped reliably with an error (#656 / #657 / #660).
        if path.to_string_lossy() != self.root_path {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch((self.children)());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == self.root_path
    }

    /// Keeps the section's fixed arrangement (drive-letter order / service arrangement / pin
    /// insertion order) in the display as well, because sorting by name would break the intended
    /// order (#656 / #657).
    fn preserves_listing_order(&self) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// The name used for the tab name and various displays. Returns the localized name, matching
    /// the address bar display.
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some((self.display_name)())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // Anything but its own root is outside this FS's jurisdiction (the same guard as
        // list_directory).
        if path.to_string_lossy() != self.root_path {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            (self.display_name)(),
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::collect_directory;
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
    use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
    use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

    /// The pseudo roots of the real sections that use this FS (in display order). The
    /// implementation is entirely shared, so the guard runs the same check while swapping in the
    /// **constants that are actually wired** (with a single hand-typed literal, a regression to an
    /// implementation that depends on the spelling specific to `drives://` would go unnoticed).
    const SECTION_ROOTS: [&str; 6] = [
        PINNED_ROOT_PATH,
        TAG_ROOT_PATH,
        DRIVES_ROOT_PATH,
        CLOUD_ROOT_PATH,
        WSL_ROOT_PATH,
        SYNCED_ROOT_PATH,
    ];

    /// The display name of the heading. `display_name` is a function pointer and cannot capture,
    /// so it is passed as a definition.
    fn section_display_name() -> String {
        "セクション".to_string()
    }

    fn fs_for(root: &'static str) -> SectionRootFileSystem {
        SectionRootFileSystem::new(
            root,
            section_display_name,
            Box::new(|| {
                vec![FileItem::new(
                    "C:".to_string(),
                    std::path::PathBuf::from("C:\\"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]
            }),
        )
    }

    fn fs() -> SectionRootFileSystem {
        fs_for(DRIVES_ROOT_PATH)
    }

    #[test]
    fn test_lists_children_at_root() {
        let fs = fs();
        let items = collect_directory(&fs, Path::new(DRIVES_ROOT_PATH)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, std::path::PathBuf::from("C:\\"));
    }

    /// Checks the infinite-recursion guard (#660) with the **real root constants of all
    /// sections**.
    ///
    /// Anything but its own root must be rejected on all three routes: listing, existence check and
    /// `get_item`. If this loosens, a consumer that lists recursively (transfer, external drag)
    /// that follows a child (a real-entity path) through this FS keeps getting the same list back,
    /// which causes a stack overflow, i.e. a failure equivalent to a hang.
    #[test]
    fn test_non_root_path_is_error() {
        for root in SECTION_ROOTS {
            let fs = fs_for(root);

            // Only its own root passes.
            assert!(
                collect_directory(&fs, Path::new(root)).is_ok(),
                "root={root}"
            );
            assert!(fs.exists(Path::new(root)), "root={root}");
            assert!(fs.get_item(Path::new(root)).is_ok(), "root={root}");

            let mut non_roots = vec![
                // Real-entity paths returned as children (the typical ones a recursive listing
                // follows).
                "C:\\".to_string(),
                r"\\wsl.localhost\Ubuntu".to_string(),
                "gdrive://root".to_string(),
                // Paths that have its own root as a prefix. They would pass if the check were
                // loosened to a prefix match.
                format!("{root}sub"),
                format!("{root}\\sub"),
                // A child of the "Tags" heading is `tag://{id}`, a **separate synthetic view**
                // (#1318). If the heading's pseudo FS took it on, it would return the contents of
                // the aggregate as the heading's list.
                format!("{TAG_ROOT_PATH}t1"),
                // The empty path (a loophole if the check were made "starts with the root" etc.).
                String::new(),
            ];
            // The headings of the other sections. The jurisdiction is strictly its own root and
            // nothing else.
            non_roots.extend(
                SECTION_ROOTS
                    .iter()
                    .filter(|r| **r != root)
                    .map(|r| r.to_string()),
            );

            for p in non_roots {
                let path = Path::new(&p);
                assert!(
                    collect_directory(&fs, path).is_err(),
                    "root={root} path={p:?}"
                );
                assert!(!fs.exists(path), "root={root} path={p:?}");
                assert!(fs.get_item(path).is_err(), "root={root} path={p:?}");
            }
        }
    }

    #[test]
    fn test_display_name_is_localized() {
        let fs = fs();
        assert_eq!(
            fs.get_display_name(Path::new(DRIVES_ROOT_PATH)).as_deref(),
            Some("セクション")
        );
        assert_eq!(
            fs.get_item(Path::new(DRIVES_ROOT_PATH)).unwrap().name,
            "セクション"
        );
    }
}
