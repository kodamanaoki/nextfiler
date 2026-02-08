use crate::domain::config::AppConfig;
use std::fs;
use std::path::PathBuf;
#[cfg(test)]
use tempfile;

pub struct ConfigRepository {
    file_path: PathBuf,
}

impl ConfigRepository {
    pub fn new(file_name: &str) -> Self {
        let file_path = PathBuf::from(file_name);
        Self { file_path }
    }

    pub fn load(&self) -> AppConfig {
        let abs_path = fs::canonicalize(&self.file_path).unwrap_or(self.file_path.clone());
        log::info!(
            "Loading config from: {:?}. (Current dir: {:?})",
            abs_path,
            std::env::current_dir().ok()
        );
        if self.file_path.exists() {
            match fs::read_to_string(&self.file_path) {
                Ok(content) => match toml::from_str::<AppConfig>(&content) {
                    Ok(config) => {
                        log::info!(
                            "Config loaded successfully: is_dual_pane={}, show_tree_view={}",
                            config.window.is_dual_pane,
                            config.window.show_tree_view
                        );
                        return config;
                    }
                    Err(e) => log::error!("Failed to parse config TOML at {:?}: {:?}", abs_path, e),
                },
                Err(e) => log::error!("Failed to read config file at {:?}: {:?}", abs_path, e),
            }
        } else {
            log::info!(
                "Config file does not exist at {:?}, using defaults.",
                abs_path
            );
        }
        AppConfig::default()
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
        let abs_path = fs::canonicalize(&self.file_path).unwrap_or(self.file_path.clone());
        log::info!(
            "Saving config to: {:?}. values: is_dual_pane={}, show_tree_view={}",
            abs_path,
            config.window.is_dual_pane,
            config.window.show_tree_view
        );
        let content = toml::to_string(config)?;
        fs::write(&self.file_path, content)?;
        log::info!("Config saved successfully to: {:?}", abs_path);
        Ok(())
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
}
