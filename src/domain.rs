pub mod config;

pub mod file_system;
pub use file_system::*;

pub mod archive_provider;
pub mod virtual_path;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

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
        assert!(!FileType::File.is_dir());
        assert!(!FileType::Symlink.is_dir());
        assert!(!FileType::Unknown.is_dir());
    }

    struct MockFileSystem;
    impl FileSystem for MockFileSystem {
        fn list_directory(
            &self,
            _path: &Path,
        ) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn set_attributes(
            &self,
            _path: &Path,
            _attributes: u32,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn create_dir(
            &self,
            _parent_path: &Path,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn create_file(
            &self,
            _parent_path: &Path,
            _base_name: &str,
        ) -> Result<PathBuf, Box<dyn std::error::Error>> {
            Ok(PathBuf::from("dummy"))
        }

        fn rename(
            &self,
            _target: &Path,
            _new_name: &str,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn delete_items(
            &self,
            _paths: &[PathBuf],
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn copy_items(
            &self,
            _srcs: &[PathBuf],
            _dest: &Path,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn move_items(
            &self,
            _srcs: &[PathBuf],
            _dest: &Path,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn duplicate_item(
            &self,
            _src: &Path,
            _new_name: &str,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn update_last_modified(
            &self,
            _path: &Path,
            _time: std::time::SystemTime,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn compress_items(
            &self,
            _srcs: &[PathBuf],
            _dest: &Path,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }

        fn extract_items(
            &self,
            _src: &Path,
            _dest: &Path,
            _owner: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    #[test]
    fn test_filesystem_parent() {
        let fs = MockFileSystem;
        let path = PathBuf::from("C:\\foo\\bar");
        let parent = fs.parent(&path);
        assert_eq!(parent, Some(PathBuf::from("C:\\foo")));

        let root = PathBuf::from("C:\\");
        let parent_root = fs.parent(&root);
        assert_eq!(parent_root, None);
    }
}
