pub mod acl;
pub mod auth;
pub mod bulk_dir_spec;
pub mod cloud_web_url;
pub mod config;
pub mod confirm_policy;
pub mod connection_profile;
pub mod connection_provider;
pub mod connection_registry;
pub mod credential;
pub mod diff_target;
pub mod drop_target;
pub mod error;
pub mod exclude_patterns;
pub mod fs_boundary_path;
pub mod fs_resolver;

pub mod file_name;
pub mod file_system;
pub use file_system::*;
pub mod file_type_group;
pub mod finish_action;
pub mod google_export;
pub use file_type_group::FileTypeGroup;
pub mod job_ui;
pub use job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    NoopJobUiDelegate, OverwriteChoice,
};
pub mod archive_format;
pub mod archive_identity;
pub mod archive_provider;
pub mod internet_shortcut;
pub mod item_metadata;
pub mod jump_list;
pub mod link;
pub mod live_search;
pub mod mouse_gesture;
pub mod name_matcher;
pub mod named_presets;
pub mod office_uri;
pub mod onedrive_models;
pub mod overlay_state;
pub mod path_patterns;
pub mod rename_assist;
pub mod romaji;
pub mod search_backend;
pub mod sharepoint_models;
pub mod shell_new;
pub mod shortcut;
pub mod split_size;
pub mod suspicious_name;
pub mod sync_status;
pub mod tag;
pub mod timestamp_shift;
pub mod timestamp_tolerance;
pub mod update_check;
pub mod user_command;
pub mod virtual_path;
pub mod virtual_trash;
pub mod visibility_filter;
pub mod watcher;
pub mod wildcard;
pub mod zone_identifier;

pub use archive_format::ArchiveFormat;
pub use archive_identity::ArchiveIdentity;
pub use archive_provider::{ArchiveEntry, ArchiveFileSystemFactory, ArchiveProvider};
pub use fs_resolver::LocationFileSystemResolver;
pub use search_backend::SearchBackendProvider;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_file_item_creation() {
        let item = FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("/tmp/test.txt"),
            FileType::File,
            123,
            None,
            0,
        );
        assert_eq!(item.name, "test.txt");
        assert_eq!(item.file_type, FileType::File);
        assert!(!item.is_dir());
    }

    #[test]
    fn test_file_type_is_dir() {
        assert!(FileType::Directory.is_dir());
        assert!(FileType::ParentDir.is_dir());
        assert!(!FileType::File.is_dir());
        assert!(!FileType::Symlink.is_dir());
        assert!(!FileType::Archive.is_dir());
        assert!(!FileType::Unknown.is_dir());
    }

    #[test]
    fn test_file_item_methods() {
        let item = FileItem::new(
            "dir".to_string(),
            PathBuf::from("/tmp/dir"),
            FileType::Directory,
            1024,
            None,
            16, // attributes
        );
        assert!(item.is_dir());
        assert_eq!(item.size, 1024);
        assert_eq!(item.attributes, 16);
    }

    use crate::tests::mocks::MockFileSystem;

    #[test]
    fn test_filesystem_parent() {
        let fs = MockFileSystem::new(vec![]);
        let path = PathBuf::from("C:\\foo\\bar");
        let parent = fs.parent(&path);
        assert_eq!(parent, Some(PathBuf::from("C:\\foo")));

        let root = PathBuf::from("C:\\");
        let parent_root = fs.parent(&root);
        assert_eq!(parent_root, None);
    }
}
