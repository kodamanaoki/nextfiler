#[cfg(test)]
mod tests {
    use nextfiler::application::history_manager::HistoryManager;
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

        manager.save_navigation_history(history.clone(), index);

        // 2. Convert to config
        let config: HistoryConfig = manager.to_config();

        assert_eq!(config.history, history);
        assert_eq!(config.current_index, index);

        // 3. Simulate app restart (new manager from config)
        let new_manager = HistoryManager::new();
        new_manager.load_state(&config);

        // 4. Verify restored state logic
        // HistoryManager itself doesn't expose get_navigation_history publicly directly in a way intended for this test usually,
        // but we can check if to_config returns the same state.
        let restored_config = new_manager.to_config();
        assert_eq!(restored_config.history, history);
        assert_eq!(restored_config.current_index, index);
    }
}
