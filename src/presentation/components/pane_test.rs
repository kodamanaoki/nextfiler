#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::ListViewOperation;
    use crate::tests::mocks::*;
    use std::sync::Arc;

    fn create_dummy_pane() -> Pane {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let factory = Box::new(MockFactory);
        let providers = vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>];
        Pane::new(
            PathBuf::from("C:\\"),
            fs.clone(),
            fs,
            None,
            None,
            None,
            factory,
            providers,
        )
    }

    #[test]
    fn test_sync_tabs() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.sync_tabs();

        let calls = calls.lock().unwrap();
        // Initial tab is created in Pane::new
        assert!(calls.iter().any(|c| c.starts_with("insert_tab(0")));
        assert!(calls.iter().any(|c| c.contains("add_close_button(0)")));
        assert!(calls.iter().any(|c| c.contains("set_current_sel(0)")));
    }

    #[test]
    fn test_add_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.add_tab(PathBuf::from("D:\\"));

        let calls = calls.lock().unwrap();
        // Index 1 (second tab)
        assert!(calls.iter().any(|c| c.starts_with("insert_tab(1")));
        assert!(calls.iter().any(|c| c.contains("add_close_button(1)")));
    }

    #[test]
    fn test_remove_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        // Add a second tab so we can remove one
        pane.add_tab(PathBuf::from("D:\\"));

        // Clear history to focus on remove_tab
        calls.lock().unwrap().clear();

        // Remove the first tab (index 0)
        let removed = pane.remove_tab(0);
        assert!(removed);

        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|c| c.contains("delete_tab(0)")));
        assert!(calls.iter().any(|c| c.contains("remove_close_button(0)")));
        // Should update selection
        assert!(calls.iter().any(|c| c.contains("set_current_sel")));
    }

    #[test]
    fn test_update_active_tab_text() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.update_active_tab_text();

        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|c| c.starts_with("set_item_text(0")));
        assert!(calls.iter().any(|c| c.contains("set_current_sel(0)")));
        assert!(
            calls
                .iter()
                .any(|c| c.contains("update_close_button_positions"))
        );
    }

    #[test]
    fn test_get_selected_paths() {
        let mut pane = create_dummy_pane();
        let mock_lv = Box::new(MockListView::new());

        // Setup mock behavior
        *mock_lv.item_count.lock().unwrap() = 2;
        mock_lv.checked_indices.lock().unwrap().push(1); // Select item at index 1

        pane.active_tab_mut().list_view = Some(mock_lv);

        // Mock items in the tab
        use crate::domain::{FileItem, FileType};
        pane.active_tab_mut().current_items = vec![
            FileItem::new(
                "item1".to_string(),
                PathBuf::from("C:\\item1"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "item2".to_string(),
                PathBuf::from("C:\\item2"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];

        let paths = pane.get_selected_paths();

        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], PathBuf::from("C:\\item2"));
    }
}
