use crate::application::navigator::Navigator;
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::ListViewOperation;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Tab {
    pub navigator: Navigator,
    pub list_view: Option<Box<dyn ListViewOperation>>,
    pub current_items: Vec<FileItem>,
    pub temp_focused_index: Option<i32>,
}

impl Tab {
    pub fn new(
        start_path: PathBuf,
        fs: Arc<dyn FileSystem>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let navigator = Navigator::new(fs, factory, providers, start_path);
        Self {
            navigator,
            list_view: None,
            current_items: Vec::new(),
            temp_focused_index: None,
        }
    }

    pub fn get_name(&self) -> String {
        match self.navigator.get_current_path() {
            VirtualPath::Physical(p) => {
                if let Some(name) = p.file_name() {
                    name.to_string_lossy().to_string()
                } else {
                    p.to_string_lossy().to_string()
                }
            }
            VirtualPath::Archive { internal_path, .. } => {
                if let Some(name) = internal_path.file_name() {
                    name.to_string_lossy().to_string()
                } else {
                    internal_path.to_string_lossy().to_string()
                }
            }
        }
    }
}
