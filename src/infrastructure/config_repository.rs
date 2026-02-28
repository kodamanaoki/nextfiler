use crate::domain::config::{AppConfig, ConfigStore};
use std::fs;
use std::path::PathBuf;
#[cfg(test)]
use tempfile;

pub struct ConfigRepository {
    file_path: PathBuf,
}

impl ConfigStore for ConfigRepository {
    fn load(&self) -> AppConfig {
        if self.file_path.exists() {
            match fs::read_to_string(&self.file_path) {
                Ok(content) => match toml::from_str::<AppConfig>(&content) {
                    Ok(config) => {
                        return config;
                    }
                    Err(e) => log::error!("Failed to parse config TOML: {:?}", e),
                },
                Err(e) => log::error!("Failed to read config file: {:?}", e),
            }
        }
        AppConfig::default()
    }

    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        let content = toml::to_string(config)?;
        fs::write(&self.file_path, content)?;
        Ok(())
    }
}

impl ConfigRepository {
    pub fn new(file_name: &str) -> Self {
        let file_path = PathBuf::from(file_name);
        Self { file_path }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_save_and_load() {
        let temp_file = tempfile::NamedTempFile::new().unwrap();
        let file_path = temp_file.path().to_str().unwrap().to_string();
        let repo = ConfigRepository::new(&file_path);

        // Ensure clean state (NamedTempFile creates the file, so it exists initially)
        // We can just use it.
        let default_config = repo.load();
        assert_eq!(default_config.window.width, 1024); // Default

        let mut new_config = default_config.clone();
        new_config.window.width = 1280;
        new_config.window.splitter_pos = Some(0.7);

        repo.save(&new_config).unwrap();

        let loaded_config = repo.load();
        assert_eq!(loaded_config.window.width, 1280);
        assert_eq!(loaded_config.window.splitter_pos, Some(0.7));

        // Cleanup is handled automatically by NamedTempFile
    }

    #[test]
    fn test_load_nonexistent_file_returns_default() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("nonexistent_config.toml");
        let repo = ConfigRepository::new(file_path.to_str().unwrap());

        let config = repo.load();
        // Should return default
        assert_eq!(config.window.width, 1024);
    }

    #[test]
    fn test_load_invalid_toml_returns_default() {
        let temp_file = tempfile::NamedTempFile::new().unwrap();
        // Write invalid TOML
        fs::write(temp_file.path(), "invalid_toml_content = [").unwrap();

        let repo = ConfigRepository::new(temp_file.path().to_str().unwrap());
        let config = repo.load();

        // Should return default and log error (logging not checked here)
        assert_eq!(config.window.width, 1024);
    }
}
