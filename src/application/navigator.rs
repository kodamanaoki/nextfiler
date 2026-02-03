use crate::domain::{FileItem, FileSystem};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Navigator {
    file_system: Arc<dyn FileSystem>,
    current_path: PathBuf,
    history: Vec<PathBuf>,
    history_index: usize,
}

impl Navigator {
    pub fn new(file_system: Arc<dyn FileSystem>, start_path: PathBuf) -> Self {
        Self {
            file_system,
            current_path: start_path.clone(),
            history: vec![start_path],
            history_index: 0,
        }
    }

    pub fn get_current_path(&self) -> &PathBuf {
        &self.current_path
    }

    pub fn set_path(&mut self, path: PathBuf) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        if !self.file_system.exists(&path) {
            return Err(format!("Path does not exist: {:?}", path).into());
        }

        // Future improvement: handle history properly if this is a new navigation vs back/forward
        // For now, simple append
        if self.history_index < self.history.len() - 1 {
            self.history.truncate(self.history_index + 1);
        }
        self.history.push(path.clone());
        self.history_index = self.history.len() - 1;
        self.current_path = path;

        self.list_current()
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        self.file_system.list_directory(&self.current_path)
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        if let Some(parent) = self.file_system.parent(&self.current_path) {
            self.set_path(parent)
        } else {
            // Already at root or error
            Ok(self.list_current()?)
        }
    }

    pub fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        self.file_system.list_drives()
    }

    // Future: go_back, go_forward
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{FileItem, FileSystem, FileType};
    use std::path::Path;

    // テスト用のモックファイルシステム
    struct MockFileSystem {
        existing_paths: Vec<PathBuf>,
    }

    impl MockFileSystem {
        fn new(paths: Vec<&str>) -> Self {
            Self {
                existing_paths: paths.iter().map(|p| PathBuf::from(p)).collect(),
            }
        }
    }

    impl FileSystem for MockFileSystem {
        fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
            // テスト用にダミーのファイルリストを返す
            Ok(vec![FileItem::new(
                "dummy.txt".to_string(),
                path.join("dummy.txt"),
                FileType::File,
                100,
                None,
                0,
            )])
        }

        fn exists(&self, path: &Path) -> bool {
            self.existing_paths.contains(&path.to_path_buf())
        }

        fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
            Ok(vec!["C:\\".to_string()])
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
    fn test_navigator_new() {
        // Navigator の初期化テスト
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = Navigator::new(fs, PathBuf::from("C:\\test"));

        assert_eq!(nav.get_current_path(), &PathBuf::from("C:\\test"));
    }

    #[test]
    fn test_navigator_set_path_success() {
        // 存在するパスへの遷移が成功することを確認
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = Navigator::new(fs, PathBuf::from("C:\\test"));

        let result = nav.set_path(PathBuf::from("C:\\test\\subdir"));
        assert!(result.is_ok());
        assert_eq!(nav.get_current_path(), &PathBuf::from("C:\\test\\subdir"));
    }

    #[test]
    fn test_navigator_set_path_nonexistent() {
        // 存在しないパスへの遷移がエラーになることを確認
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let mut nav = Navigator::new(fs, PathBuf::from("C:\\test"));

        let result = nav.set_path(PathBuf::from("C:\\nonexistent"));
        assert!(result.is_err());
        // パスは変更されていないことを確認
        assert_eq!(nav.get_current_path(), &PathBuf::from("C:\\test"));
    }

    #[test]
    fn test_navigator_go_up() {
        // 親ディレクトリへの遷移テスト
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\subdir", "C:\\test"]));
        let mut nav = Navigator::new(fs, PathBuf::from("C:\\test\\subdir"));

        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(nav.get_current_path(), &PathBuf::from("C:\\test"));
    }
}
