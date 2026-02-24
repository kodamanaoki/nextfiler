use super::WindowState;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use std::path::{Path, PathBuf};

impl WindowState {
    pub fn find_tree_item_by_path(&self, path: &Path) -> Option<isize> {
        TreeController::find_tree_item_by_path(self, path)
    }

    pub fn sync_tree_with_current_path(&mut self) {
        TreeController::sync_tree_with_current_path(self)
    }

    /// 指定されたツリー項目の子要素を読み込んで挿入する
    pub fn populate_tree_children(&mut self, h_item: isize, path: &Path) {
        TreeController::populate_tree_children(self, h_item, path)
    }

    pub fn refresh_tree_path(&mut self, path: &Path) {
        TreeController::refresh_tree_path(self, path)
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(&self) -> Option<PathBuf> {
        TreeController::get_tree_selected_path(self)
    }
}
