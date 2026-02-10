use super::WindowState;
use std::path::PathBuf;

impl WindowState {
    pub fn handle_file_op_complete(&mut self, _op_type: usize) {
        if self.processing_tasks_count > 0 {
            self.processing_tasks_count -= 1;
        }
        self.update_status_bar();
        // Refresh all panes and sync tree to show changes
        let _ = self.refresh_all_panes();

        // Suppress auto-navigation during refresh
        self.ignore_tree_selection_change = true;

        // Update TreeView content (Active path and its parent)
        if let Some(pane) = self.panes.get(self.active_pane_index) {
            let path = pane.get_current_path().to_path_buf();
            self.refresh_tree_path(&path);
            if let Some(parent) = path.parent() {
                self.refresh_tree_path(parent);
            }
        }

        self.ignore_tree_selection_change = false;

        // Sync Logic
        // Check if there is a pending tree selection (e.g. from rename)
        if let Some(pending_path) = self.pending_tree_selection_path.take() {
            // Expand parent first to ensure node exists
            if let Some(parent) = pending_path.parent() {
                self.refresh_tree_path(parent);
            }

            if let Some(h_item) = self.find_tree_item_by_path(&pending_path) {
                if let Some(tv) = &self.tree_view {
                    tv.select_item(h_item);
                }
            }
        } else {
            let current_pane_path = if let Some(pane) = self.panes.get(self.active_pane_index) {
                pane.get_current_path().to_path_buf()
            } else {
                PathBuf::new()
            };

            if self.find_tree_item_by_path(&current_pane_path).is_some() {
                // Path exists (Copy/Properties), restore selection
                self.sync_tree_with_current_path();
            } else {
                // Path gone (Delete), sync pane to whatever Tree selected (Parent)
                if let Some(tree_path) = self.get_tree_selected_path() {
                    if let Some(pane) = self.panes.get_mut(self.active_pane_index) {
                        use crate::domain::virtual_path::VirtualPath;
                        if pane
                            .navigator
                            .set_path(VirtualPath::from_physical(tree_path))
                            .is_ok()
                        {
                            let _ = self.refresh_active_pane(None);
                        }
                    }
                }
            }
        }

        // Restore focus
        self.restore_focus();
    }
}
