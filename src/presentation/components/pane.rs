use crate::application::navigator::Navigator;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::listview::ListView;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Pane {
    pub navigator: Navigator,
    pub list_view: Option<ListView>,
    pub current_items: Vec<crate::domain::FileItem>,
    pub temp_focused_index: Option<i32>,
}

impl Pane {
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

    pub fn get_current_path(&self) -> &VirtualPath {
        self.navigator.get_current_path()
    }

    pub fn get_selected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(lv) = &self.list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i) {
                    if let Some(item) = self.current_items.get(i as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
            if paths.is_empty() {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = self.current_items.get(index as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
        }
        paths
    }

    pub fn get_focused_index(&self) -> Option<i32> {
        self.list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index())
    }

    pub fn set_temp_focused_index(&mut self, index: Option<i32>) {
        self.temp_focused_index = index;
    }
}
