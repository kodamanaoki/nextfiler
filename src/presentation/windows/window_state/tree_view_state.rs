use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::treeview::TreeView;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct TreeViewState {
    pub view: Option<TreeView>,
    pub ignore_selection_change: bool,
    pub item_map: HashMap<isize, VirtualPath>,
    pub pending_selection_path: Option<VirtualPath>,
    /// 非同期読み込み中のツリーアイテムハンドルのセット（二重ロード防止）
    pub loading_items: HashSet<isize>,
}

impl TreeViewState {
    pub fn new(_fs: std::sync::Arc<dyn crate::domain::FileSystem>) -> Self {
        Self::default()
    }
}
