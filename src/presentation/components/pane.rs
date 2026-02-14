use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::tab_control::TabControl;
use crate::presentation::windows::window_state::tab::Tab;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Pane {
    pub tabs: Vec<Tab>,
    pub active_tab_index: usize,
    pub tab_control: Option<TabControl>,
    pub fs: Arc<dyn FileSystem>,
    pub archive_factory: Arc<dyn ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn ArchiveProvider>>,
}

impl Pane {
    pub fn new(
        start_path: PathBuf,
        fs: Arc<dyn FileSystem>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let initial_tab = Tab::new(
            start_path,
            fs.clone(),
            factory.clone_box(),
            providers.clone(),
        );
        Self {
            tabs: vec![initial_tab],
            active_tab_index: 0,
            tab_control: None,
            fs,
            archive_factory: Arc::from(factory),
            archive_providers: providers,
        }
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab_index]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab_index]
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        self.active_tab().navigator.get_current_path()
    }

    pub fn get_selected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let tab = self.active_tab();
        if let Some(lv) = &tab.list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i) {
                    if let Some(item) = tab.current_items.get(i as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
            if paths.is_empty() {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = tab.current_items.get(index as usize) {
                        paths.push(item.path.clone());
                    }
                }
            }
        }
        paths
    }

    pub fn get_focused_index(&self) -> Option<i32> {
        self.active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index())
    }

    pub fn set_temp_focused_index(&mut self, index: Option<i32>) {
        self.active_tab_mut().temp_focused_index = index;
    }

    pub fn sync_tabs(&mut self) {
        if let Some(tc) = &mut self.tab_control {
            for (i, tab) in self.tabs.iter().enumerate() {
                tc.insert_tab(i, &tab.get_name());
                tc.add_close_button(i);
            }
            tc.set_current_sel(self.active_tab_index);
        }
    }

    pub fn update_active_tab_text(&self) {
        if let Some(tc) = &self.tab_control {
            tc.set_item_text(self.active_tab_index, &self.active_tab().get_name());
            tc.set_current_sel(self.active_tab_index);
            // テキスト幅の変化でタブ矩形が変わる可能性があるため、ボタン位置を更新
            tc.update_close_button_positions();
        }
    }

    pub fn add_tab(&mut self, path: PathBuf) -> usize {
        let new_tab = Tab::new(
            path,
            self.fs.clone(),
            self.archive_factory.clone_box(),
            self.archive_providers.clone(),
        );
        self.tabs.push(new_tab);
        let new_index = self.tabs.len() - 1;

        if let Some(tc) = &mut self.tab_control {
            tc.insert_tab(new_index, &self.tabs[new_index].get_name());
            tc.add_close_button(new_index);
        }
        new_index
    }

    pub fn remove_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }

        self.tabs.remove(index);
        if let Some(tc) = &mut self.tab_control {
            tc.delete_tab(index);
            tc.remove_close_button(index);
        }

        if self.active_tab_index >= self.tabs.len() {
            self.active_tab_index = self.tabs.len() - 1;
        }

        if let Some(tc) = &self.tab_control {
            tc.set_current_sel(self.active_tab_index);
        }
        true
    }
}
