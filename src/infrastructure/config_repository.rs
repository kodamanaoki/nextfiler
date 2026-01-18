use crate::domain::config::AppConfig;
use std::fs;
use std::path::PathBuf;

pub struct ConfigRepository {
    file_path: PathBuf,
}

impl ConfigRepository {
    pub fn new(file_name: &str) -> Self {
        let file_path = PathBuf::from(file_name);
        Self { file_path }
    }

    pub fn load(&self) -> AppConfig {
        if self.file_path.exists() {
            if let Ok(content) = fs::read_to_string(&self.file_path) {
                if let Ok(config) = toml::from_str(&content) {
                    return config;
                }
            }
        }
        AppConfig::default()
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        let content = toml::to_string(config)?;
        fs::write(&self.file_path, content)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WindowConfig;
    use std::fs;

    #[test]
    fn test_save_and_load() {
        let file_name = "test_config.toml";
        let repo = ConfigRepository::new(file_name);

        // Ensure clean state
        if PathBuf::from(file_name).exists() {
            fs::remove_file(file_name).unwrap();
        }

        let default_config = repo.load();
        assert_eq!(default_config.window.width, 1024); // Default

        let mut new_config = default_config.clone();
        new_config.window.width = 1280;
        new_config.window.splitter_pos = 0.7;

        repo.save(&new_config).unwrap();

        let loaded_config = repo.load();
        assert_eq!(loaded_config.window.width, 1280);
        assert_eq!(loaded_config.window.splitter_pos, 0.7);

        // Cleanup
        fs::remove_file(file_name).unwrap();
    }
}
