use super::WindowState;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::TreeViewOperation;
use std::path::{Path, PathBuf};

pub struct TreeController;

impl TreeController {
    pub fn find_tree_item_by_path(state: &WindowState, path: &Path) -> Option<isize> {
        for (h_item, p) in &state.ui.tree_view_state.item_map {
            if p == path {
                return Some(*h_item);
            }
        }
        None
    }

    pub fn sync_tree_with_current_path(state: &mut WindowState) {
        let current_vpath = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        if state.ui.tree_view_state.view.is_some() {
            state.ui.tree_view_state.ignore_selection_change = true;

            // 展開すべきパスのリストを作成する
            let mut paths_to_expand = Vec::new();
            let mut temp_path = current_vpath.clone();

            paths_to_expand.push(temp_path.to_path_buf());

            // 親を辿る
            while let Some(parent) = temp_path.parent() {
                paths_to_expand.push(parent.to_path_buf());
                temp_path = parent;
            }

            // ドライブ（物理パスのルート）の場合、「このPC」を親として追加する
            if let VirtualPath::Physical(p) = &temp_path
                && p.parent().is_none()
            {
                let pc_vpath =
                    VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
                paths_to_expand.push(pc_vpath.to_path_buf());
            }

            paths_to_expand.reverse();

            for path in paths_to_expand {
                let h_item = if let Some(h) = Self::find_tree_item_by_path(state, &path) {
                    h
                } else {
                    // 親ノードを展開して子を追加
                    if let Some(parent_path) = path.parent()
                        && let Some(h_parent) = Self::find_tree_item_by_path(state, parent_path)
                    {
                        Self::populate_tree_children(state, h_parent, parent_path);
                    }

                    // 特別に「このPC」の子供としてドライブ（C:\等）を探すケースを考慮
                    if let Some(h_pc) = Self::find_tree_item_by_path(
                        state,
                        &PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
                    ) {
                        Self::populate_tree_children(
                            state,
                            h_pc,
                            &PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
                        );
                    }

                    // リトライ
                    match Self::find_tree_item_by_path(state, &path) {
                        Some(h) => h,
                        None => continue,
                    }
                };
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.expand(h_item);
                }
            }

            // 最後に選択
            let final_path = current_vpath.to_path_buf();
            if let Some(h_item) = Self::find_tree_item_by_path(state, &final_path)
                && let Some(tv) = &state.ui.tree_view_state.view
            {
                tv.select_item(h_item);
            }

            state.ui.tree_view_state.ignore_selection_change = false;
        }
    }

    /// 指定されたツリー項目の子要素を読み込んで挿入する
    pub fn populate_tree_children(state: &mut WindowState, h_item: isize, path: &Path) {
        if let Some(tv) = &state.ui.tree_view_state.view {
            let h_child = tv.get_child(h_item);

            if h_child != 0 {
                // ダミー子アイテムかチェック
                let trimmed = tv.get_item_text(h_child);

                if trimmed.is_empty() {
                    // ダミーなので削除して中身を埋める
                    tv.delete_item(h_child);

                    let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
                        state.services.shell_fs.clone()
                    } else {
                        state.services.file_system.clone()
                    };
                    if let Ok(items) = fs.list_directory(path) {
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
                            state
                                .ui
                                .tree_view_state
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

    pub fn refresh_tree_path(state: &mut WindowState, path: &Path) {
        if let Some(h_item) = Self::find_tree_item_by_path(state, path)
            && let Some(tv) = &state.ui.tree_view_state.view
        {
            tv.delete_children(h_item);
            // Clean up map
            state
                .ui
                .tree_view_state
                .item_map
                .retain(|_, p| !p.starts_with(path) || p == path);

            // Repopulate
            let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
                state.services.shell_fs.clone()
            } else {
                state.services.file_system.clone()
            };
            if let Ok(items) = fs.list_directory(path) {
                let mut dirs: Vec<_> = items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));

                for dir in dirs {
                    if dir.name == "." || dir.name == ".." {
                        continue;
                    }
                    let icon_index =
                        crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                    let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                    state
                        .ui
                        .tree_view_state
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
    pub fn get_tree_selected_path(state: &WindowState) -> Option<PathBuf> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        state.ui.tree_view_state.item_map.get(&h_item).cloned()
    }
}
