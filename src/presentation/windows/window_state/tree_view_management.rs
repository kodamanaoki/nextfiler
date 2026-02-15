use super::WindowState;
use std::path::{Path, PathBuf};

impl WindowState {
    pub fn find_tree_item_by_path(&self, path: &Path) -> Option<isize> {
        for (h_item, p) in &self.tree_view_state.item_map {
            if p == path {
                return Some(*h_item);
            }
        }
        None
    }

    pub fn sync_tree_with_current_path(&mut self) {
        let current_path = self.pane_manager.panes[self.pane_manager.active_pane_index]
            .active_tab()
            .navigator
            .get_current_path()
            .to_path_buf();

        if self.tree_view_state.view.is_some() {
            self.tree_view_state.ignore_selection_change = true;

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
                let h_item = if let Some(h) = self.find_tree_item_by_path(path) {
                    h
                } else {
                    // 親ノードを展開して子を追加
                    if let Some(parent) = path.parent()
                        && let Some(h_parent) = self.find_tree_item_by_path(parent)
                    {
                        self.populate_tree_children(h_parent, parent);
                    }
                    // リトライ
                    match self.find_tree_item_by_path(path) {
                        Some(h) => h,
                        None => continue,
                    }
                };
                if let Some(tv) = &self.tree_view_state.view {
                    tv.expand(h_item);
                }
            }

            // 最後に選択
            if let Some(h_item) = self.find_tree_item_by_path(&current_path)
                && let Some(tv) = &self.tree_view_state.view
            {
                tv.select_item(h_item);
            }

            self.tree_view_state.ignore_selection_change = false;
        }
    }

    /// 指定されたツリー項目の子要素を読み込んで挿入する
    pub fn populate_tree_children(&mut self, h_item: isize, path: &Path) {
        if let Some(tv) = &self.tree_view_state.view {
            let tv_hwnd = tv.get_handle();
            unsafe {
                use windows::Win32::Foundation::{LPARAM, WPARAM};
                use windows::Win32::UI::Controls::{
                    HTREEITEM, TVGN_CHILD, TVIF_TEXT, TVITEMW, TVM_DELETEITEM, TVM_GETITEMW,
                    TVM_GETNEXTITEM,
                };
                use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

                let h_child = SendMessageW(
                    tv_hwnd,
                    TVM_GETNEXTITEM,
                    Some(WPARAM(TVGN_CHILD as usize)),
                    Some(LPARAM(h_item)),
                );

                if h_child.0 != 0 {
                    // ダミー子アイテムかチェック
                    use crate::presentation::constants::layout::MAX_PATH_BUFFER_SIZE;
                    let mut buffer = [0u16; MAX_PATH_BUFFER_SIZE];
                    let mut item = TVITEMW {
                        mask: TVIF_TEXT,
                        hItem: HTREEITEM(h_child.0),
                        pszText: windows::core::PWSTR(buffer.as_mut_ptr()),
                        cchTextMax: MAX_PATH_BUFFER_SIZE as i32,
                        ..Default::default()
                    };

                    SendMessageW(
                        tv_hwnd,
                        TVM_GETITEMW,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );

                    let text = String::from_utf16_lossy(&buffer);
                    let trimmed = text.trim_matches(char::from(0));

                    if trimmed.is_empty() {
                        // ダミーなので削除して中身を埋める
                        SendMessageW(
                            tv_hwnd,
                            TVM_DELETEITEM,
                            Some(WPARAM(0)),
                            Some(LPARAM(h_child.0)),
                        );

                        if let Ok(items) = self.file_system.list_directory(path) {
                            let mut dirs: Vec<_> =
                                items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                            dirs.sort_by(|a, b| a.name.cmp(&b.name));

                            for dir in dirs {
                                if dir.name == "." || dir.name == ".." {
                                    continue;
                                }
                                let icon_index =
                                    crate::presentation::icon_helper::get_file_icon_index(
                                        &dir.path,
                                    );
                                let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                                self.tree_view_state
                                    .item_map
                                    .insert(h_new, dir.path.clone());
                                // 子アイテムにダミーを追加
                                tv.insert_item("", Some(h_new), 0, -1);
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn refresh_tree_path(&mut self, path: &Path) {
        if let Some(h_item) = self.find_tree_item_by_path(path)
            && let Some(tv) = &self.tree_view_state.view
        {
            tv.delete_children(h_item);
            // Clean up map
            self.tree_view_state
                .item_map
                .retain(|_, p| !p.starts_with(path) || p == path);

            // Repopulate
            if let Ok(items) = self.file_system.list_directory(path) {
                let mut dirs: Vec<_> = items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));

                for dir in dirs {
                    if dir.name == "." || dir.name == ".." {
                        continue;
                    }
                    let icon_index =
                        crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                    let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                    self.tree_view_state
                        .item_map
                        .insert(h_new, dir.path.clone());
                    // Add dummy to child
                    tv.insert_item("", Some(h_new), 0, -1);
                }
            }
            // Ensure expanded
            tv.expand(h_item);
        }
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(&self) -> Option<PathBuf> {
        let tv = self.tree_view_state.view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        self.tree_view_state.item_map.get(&h_item).cloned()
    }
}
