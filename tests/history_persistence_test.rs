#[cfg(test)]
mod tests {
    use nextfiler::application::history_manager::HistoryManager;
    use nextfiler::application::registered_folder_manager::RegisteredFolderManager;
    use nextfiler::domain::config::HistoryConfig;

    #[test]
    fn test_history_persistence_flow() {
        // 1. Setup initial history
        let manager = HistoryManager::new();
        let history = vec![
            "C:\\".to_string(),
            "C:\\Users".to_string(),
            "C:\\Windows".to_string(),
        ];
        let index = 1;

        manager
            .save_navigation_history(history.clone(), index)
            .unwrap();

        // 2. Convert to config
        let config: HistoryConfig = manager.to_config().unwrap();

        assert_eq!(config.history, history);
        assert_eq!(config.current_index, index);

        // 3. Simulate app restart (new manager from config)
        let new_manager = HistoryManager::new();
        new_manager.load_state(&config).unwrap();

        // 4. Verify restored state logic
        let restored_config = new_manager.to_config().unwrap();
        assert_eq!(restored_config.history, history);
        assert_eq!(restored_config.current_index, index);
    }

    #[test]
    fn test_input_history_and_registered_persistence() {
        // The state built up through the add_history / add API is restored exactly via
        // to_config → load_state
        let history_manager = HistoryManager::new();
        history_manager.add_history("C:\\Work".to_string()).unwrap();
        history_manager
            .add_history("C:\\Projects".to_string())
            .unwrap();
        history_manager.add_history("C:\\Temp".to_string()).unwrap();

        let folder_manager = RegisteredFolderManager::new();
        folder_manager.add("D:\\Shared".to_string());
        folder_manager.add("E:\\Backup".to_string());

        let config = history_manager.to_config().unwrap();
        let folders = folder_manager.to_vec();

        // Restore into new managers
        let restored_history = HistoryManager::new();
        restored_history.load_state(&config).unwrap();
        let restored_folders = RegisteredFolderManager::new();
        restored_folders.load_state(&folders);

        let input = restored_history.get_history().unwrap();
        assert_eq!(input.len(), 3);
        // With add_history, the one added last comes first
        assert_eq!(input[0], "C:\\Temp");
        assert_eq!(input[1], "C:\\Projects");
        assert_eq!(input[2], "C:\\Work");

        let reg = restored_folders.get();
        assert_eq!(reg.len(), 2);
        assert_eq!(reg[0].path, "D:\\Shared");
        assert_eq!(reg[1].path, "E:\\Backup");
    }

    #[test]
    fn test_all_history_types_persist_together() {
        // All 3 kinds — navigation history, input history and bookmarks — are persisted correctly
        // at the same time
        let history_manager = HistoryManager::new();
        history_manager
            .save_navigation_history(vec!["C:\\a".to_string(), "C:\\b".to_string()], 1)
            .unwrap();
        history_manager
            .add_history("C:\\input1".to_string())
            .unwrap();

        let folder_manager = RegisteredFolderManager::new();
        folder_manager.add("C:\\fav1".to_string());

        let config = history_manager.to_config().unwrap();
        let folders = folder_manager.to_vec();

        let restored_history = HistoryManager::new();
        restored_history.load_state(&config).unwrap();
        let restored_folders = RegisteredFolderManager::new();
        restored_folders.load_state(&folders);

        let (nav, idx) = restored_history.get_navigation_history().unwrap();
        assert_eq!(nav, vec!["C:\\a", "C:\\b"]);
        assert_eq!(idx, 1);

        let input = restored_history.get_history().unwrap();
        assert_eq!(input, vec!["C:\\input1"]);

        let reg = restored_folders.get();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].path, "C:\\fav1");
    }
}
