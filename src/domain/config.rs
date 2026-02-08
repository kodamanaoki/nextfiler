use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub window: WindowConfig,
    pub language: Option<String>,
    pub theme: Option<ThemeConfig>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ThemeConfig {
    pub mode: String, // "system", "light", "dark"
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WindowConfig {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_maximized: bool,
    pub is_dual_pane: bool,
    pub show_tree_view: bool,
    pub splitter_pos: Option<f32>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            x: 100, // Default position
            y: 100,
            width: 1024,
            height: 768,
            is_maximized: false,
            is_dual_pane: false,
            show_tree_view: true,
            splitter_pos: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_window_config_default() {
        // WindowConfig のデフォルト値が期待通りであることを確認
        let config = WindowConfig::default();
        assert_eq!(config.x, 100);
        assert_eq!(config.y, 100);
        assert_eq!(config.width, 1024);
        assert_eq!(config.height, 768);
        assert!(!config.is_maximized);
        assert!(!config.is_dual_pane);
        assert!(config.show_tree_view);
        assert_eq!(config.splitter_pos, None);
    }

    #[test]
    fn test_app_config_serialization() {
        // AppConfig がシリアライズ・デシリアライズ可能であることを確認
        let config = AppConfig::default();
        let toml_str = toml::to_string(&config).expect("シリアライズに失敗");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("デシリアライズに失敗");

        assert_eq!(loaded.window.width, config.window.width);
        assert_eq!(loaded.window.height, config.window.height);
        assert_eq!(loaded.window.splitter_pos, config.window.splitter_pos);
    }
}
