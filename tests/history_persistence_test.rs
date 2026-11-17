#[cfg(test)]
mod tests {
    use nextfiler::application::history_manager::HistoryManager;
    use nextfiler::application::registered_folder_manager::RegisteredFolderManager;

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
}
