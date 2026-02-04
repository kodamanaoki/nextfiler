use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::{FileItem, FileSystem};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Navigator {
    local_fs: Arc<dyn FileSystem>,
    current_fs: Arc<dyn FileSystem>,
    current_path: VirtualPath,
    history: Vec<VirtualPath>,
    history_index: usize,
    providers: Vec<Arc<dyn ArchiveProvider>>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
}

impl Navigator {
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
        start_path: PathBuf,
    ) -> Self {
        let initial_path = VirtualPath::from_physical(start_path);
        Self {
            local_fs: local_fs.clone(),
            current_fs: local_fs,
            current_path: initial_path.clone(),
            history: vec![initial_path],
            history_index: 0,
            providers,
            archive_fs_factory,
        }
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        &self.current_path
    }

    pub fn set_path(
        &mut self,
        path: VirtualPath,
    ) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        match &path {
            VirtualPath::Physical(p) => {
                if !self.local_fs.exists(p) {
                    return Err(format!("Path does not exist: {:?}", p).into());
                }
                self.current_fs = self.local_fs.clone();
            }
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                let mut need_create_fs = true;
                if let VirtualPath::Archive {
                    archive_path: current_arch,
                    ..
                } = &self.current_path
                {
                    if current_arch == archive_path {
                        need_create_fs = false;
                    }
                }

                if need_create_fs {
                    let provider = self
                        .providers
                        .iter()
                        .find(|p| p.supports(archive_path))
                        .ok_or_else(|| {
                            format!("No provider found for archive: {:?}", archive_path)
                        })?;

                    self.current_fs = self
                        .archive_fs_factory
                        .create(archive_path.clone(), provider.clone());
                }

                if !self.current_fs.exists(internal_path) {
                    return Err(
                        format!("Path does not exist in archive: {:?}", internal_path).into(),
                    );
                }
            }
        }

        if self.history_index < self.history.len() - 1 {
            self.history.truncate(self.history_index + 1);
        }
        self.history.push(path.clone());
        self.history_index = self.history.len() - 1;
        self.current_path = path;

        self.list_current()
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        match &self.current_path {
            VirtualPath::Physical(p) => self.current_fs.list_directory(p),
            VirtualPath::Archive { internal_path, .. } => {
                self.current_fs.list_directory(internal_path)
            }
        }
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        if let Some(parent) = self.current_path.parent() {
            self.set_path(parent)
        } else {
            Ok(self.list_current()?)
        }
    }

    pub fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        self.local_fs.list_drives()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
    use crate::domain::{FileItem, FileType};
    use std::path::{Path, PathBuf};

    struct MockArchiveProvider;
    impl ArchiveProvider for MockArchiveProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(&self, _: &Path) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
        ) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn exists(&self, _: &Path, _: &Path) -> bool {
            true
        }
        fn read_entry(&self, _: &Path, _: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
    }

    struct MockFactory;
    impl ArchiveFileSystemFactory for MockFactory {
        fn create(&self, _: PathBuf, _: Arc<dyn ArchiveProvider>) -> Arc<dyn FileSystem> {
            Arc::new(MockFileSystem::new(vec![]))
        }

        fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
            Box::new(MockFactory)
        }
    }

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
        fn set_attributes(&self, _: &Path, _: u32) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn create_dir(&self, _: &Path, _: Option<isize>) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn create_file(&self, _: &Path, _: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
            Ok(PathBuf::from("dummy"))
        }
        fn rename(
            &self,
            _: &Path,
            _: &str,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn delete_items(
            &self,
            _: &[PathBuf],
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn copy_items(
            &self,
            _: &[PathBuf],
            _: &Path,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn move_items(
            &self,
            _: &[PathBuf],
            _: &Path,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn duplicate_item(
            &self,
            _: &Path,
            _: &str,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn update_last_modified(
            &self,
            _: &Path,
            _: std::time::SystemTime,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn compress_items(
            &self,
            _: &[PathBuf],
            _: &Path,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
        fn extract_items(
            &self,
            _: &Path,
            _: &Path,
            _: Option<isize>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    #[test]
    fn test_navigator_new() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = Navigator::new(fs, Box::new(MockFactory), vec![], PathBuf::from("C:\\test"));

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_set_path_success() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = Navigator::new(fs, Box::new(MockFactory), vec![], PathBuf::from("C:\\test"));

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from(
            "C:\\test\\subdir",
        )));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test\\subdir"))
        );
    }

    #[test]
    fn test_navigator_set_path_nonexistent() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let mut nav = Navigator::new(fs, Box::new(MockFactory), vec![], PathBuf::from("C:\\test"));

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\nonexistent")));
        assert!(result.is_err());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\subdir", "C:\\test"]));
        let mut nav = Navigator::new(
            fs,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test\\subdir"),
        );

        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }
}
