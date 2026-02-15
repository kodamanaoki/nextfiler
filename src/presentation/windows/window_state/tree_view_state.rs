use crate::presentation::components::treeview::TreeView;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Default)]
pub struct TreeViewState {
    pub view: Option<TreeView>,
    pub ignore_selection_change: bool,
    pub item_map: HashMap<isize, PathBuf>,
    pub pending_selection_path: Option<PathBuf>,
}

impl TreeViewState {
    pub fn new(_fs: std::sync::Arc<dyn crate::domain::FileSystem>) -> Self {
        Self::default()
    }
}
