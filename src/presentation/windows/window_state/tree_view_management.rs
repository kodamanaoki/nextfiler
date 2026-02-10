use super::WindowState;
use std::path::{Path, PathBuf};

impl WindowState {
    pub fn find_tree_item_by_path(&self, path: &Path) -> Option<isize> {
        for (h_item, p) in &self.tree_item_map {
            if p == path {
                return Some(*h_item);
            }
        }
        None
    }

    pub fn sync_tree_with_current_path(&mut self) {
        if !self.show_tree_view {
            return;
        }

        let current_path = self.panes[self.active_pane_index]
            .navigator
            .get_current_path()
            .to_path_buf();

        if let Some(tv) = &self.tree_view {
            // ルートから順に展開していく
            let mut components = Vec::new();
            let mut p = current_path.as_path();
            while let Some(parent) = p.parent() {
                components.push(p);
                p = parent;
            }
            components.push(p); // ルート (C:\等) を追加
            components.reverse();

            for path in components {
                if let Some(h_item) = self.find_tree_item_by_path(path) {
                    // TreeView の expand はダミーを消して中身を埋める処理が必要
                    // MainWindowActions::handle_wm_notify で TVN_ITEMEXPANDINGW は処理しているが
                    // プログラムからの展開（TVM_EXPAND）では TVN_ITEMEXPANDING は送られないことがある（TVE_EXPANDフラグに依存）
                    // 確実に展開させるため、TVM_EXPAND を送る
                    tv.expand(h_item);
                }
            }

            // 最後に選択
            if let Some(h_item) = self.find_tree_item_by_path(&current_path) {
                tv.select_item(h_item);
            }
        }
    }

    pub fn refresh_tree_path(&mut self, path: &Path) {
        if let Some(h_item) = self.find_tree_item_by_path(path) {
            if let Some(tv) = &self.tree_view {
                tv.delete_children(h_item);
                // Clean up map
                self.tree_item_map
                    .retain(|_, p| !p.starts_with(path) || p == path);

                // Repopulate
                if let Ok(items) = self.file_system.list_directory(path) {
                    let mut dirs: Vec<_> =
                        items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                    dirs.sort_by(|a, b| a.name.cmp(&b.name));

                    for dir in dirs {
                        if dir.name == "." || dir.name == ".." {
                            continue;
                        }
                        let icon_index =
                            crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                        let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                        self.tree_item_map.insert(h_new, dir.path.clone());
                        // Add dummy to child
                        tv.insert_item("", Some(h_new), 0, -1);
                    }
                }
                // Ensure expanded
                tv.expand(h_item);
            }
        }
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(&self) -> Option<PathBuf> {
        let tv = self.tree_view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        self.tree_item_map.get(&h_item).cloned()
    }
}
