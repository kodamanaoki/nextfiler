use serde::{Deserialize, Serialize};

pub trait ConfigStore: Send + Sync {
    fn load(&self) -> AppConfig;
    fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>>;
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RegisteredFolder {
    pub path: String,
    pub label: Option<String>,
}

impl RegisteredFolder {
    pub fn new(path: String) -> Self {
        Self { path, label: None }
    }

    /// UI表示に使う文字列を返す。label が None の場合はパスの末尾コンポーネントを使う。
    pub fn display_label(&self) -> &str {
        if let Some(label) = &self.label {
            label
        } else {
            self.path
                .rsplit(['\\', '/'])
                .find(|s| !s.is_empty())
                .unwrap_or(&self.path)
        }
    }
}

#[derive(Default, Serialize, Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub window: WindowConfig,
    pub language: Option<String>,
    pub theme: Option<ThemeConfig>,
    pub history: Option<HistoryConfig>,
    pub sharepoint: Option<SharePointConfig>,
    pub onedrive: Option<OneDriveConfig>,
    pub registered_folders: Option<Vec<RegisteredFolder>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct HistoryConfig {
    pub history: Vec<String>,
    pub current_index: usize,
    pub input_history: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ThemeConfig {
    pub mode: String, // "system", "light", "dark"
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SharePointConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct OneDriveConfig {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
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
    pub left_pane_path: Option<String>,
    pub right_pane_path: Option<String>,
    pub left_tabs: Option<Vec<String>>,
    pub left_active_tab_index: Option<usize>,
    pub right_tabs: Option<Vec<String>>,
    pub right_active_tab_index: Option<usize>,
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
            left_pane_path: None,
            right_pane_path: None,
            left_tabs: None,
            left_active_tab_index: None,
            right_tabs: None,
            right_active_tab_index: None,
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
        assert_eq!(config.left_pane_path, None);
        assert_eq!(config.right_pane_path, None);
        assert_eq!(config.left_tabs, None);
        assert_eq!(config.left_active_tab_index, None);
        assert_eq!(config.right_tabs, None);
        assert_eq!(config.right_active_tab_index, None);
    }

    #[test]
    fn test_app_config_serialization() {
        // AppConfig がシリアライズ・デシリアライズ可能であることを確認
        let config = AppConfig::default();
        let toml_str = toml::to_string(&config).expect(&crate::fl!("error-serialize-failed"));
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        assert_eq!(loaded.window.width, config.window.width);
        assert_eq!(loaded.window.height, config.window.height);
        assert_eq!(loaded.window.splitter_pos, config.window.splitter_pos);
    }

    #[test]
    fn test_theme_config_default() {
        let config = ThemeConfig::default();
        // Since it derives Default, string defaults to empty
        assert_eq!(config.mode, "");
        assert_eq!(config.font_family, None);
        assert_eq!(config.font_size, None);
    }

    #[test]
    fn test_app_config_with_theme() {
        let config = AppConfig {
            theme: Some(ThemeConfig {
                mode: "dark".to_string(),
                font_family: Some("Consolas".to_string()),
                font_size: Some(12),
            }),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let theme = loaded.theme.expect("Theme should be present");
        assert_eq!(theme.mode, "dark");
        assert_eq!(theme.font_family, Some("Consolas".to_string()));
        assert_eq!(theme.font_size, Some(12));
    }

    #[test]
    fn test_app_config_with_language() {
        let config = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        assert_eq!(loaded.language, Some("ja".to_string()));
    }

    #[test]
    fn test_history_config_default() {
        let config = HistoryConfig::default();
        assert!(config.history.is_empty());
    }

    #[test]
    fn test_app_config_with_history() {
        let mut config = AppConfig::default();
        let history_config = HistoryConfig {
            history: vec!["C:\\test1".to_string(), "C:\\test2".to_string()],
            current_index: 1,
            input_history: vec!["C:\\input".to_string()],
        };
        config.history = Some(history_config);
        config.registered_folders = Some(vec![RegisteredFolder::new("D:\\data".to_string())]);

        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let history = loaded.history.expect("History should be present");
        assert_eq!(history.history.len(), 2);
        assert_eq!(history.history[0], "C:\\test1");
        assert_eq!(history.current_index, 1);
        assert_eq!(history.input_history.len(), 1);
        assert_eq!(history.input_history[0], "C:\\input");
        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders[0].path, "D:\\data");
    }

    #[test]
    fn test_registered_folder_display_label_with_label() {
        let mut f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        f.label = Some("プロジェクト".to_string());
        assert_eq!(f.display_label(), "プロジェクト");
    }

    #[test]
    fn test_registered_folder_display_label_no_label() {
        let f = RegisteredFolder::new("C:\\Projects\\foo".to_string());
        assert_eq!(f.display_label(), "foo");
    }

    #[test]
    fn test_registered_folder_display_label_no_label_forward_slash() {
        let f = RegisteredFolder::new("sharepoint://sites/data".to_string());
        assert_eq!(f.display_label(), "data");
    }

    #[test]
    fn test_onedrive_config_default() {
        let config = OneDriveConfig::default();
        assert_eq!(config.client_id, None);
        assert_eq!(config.tenant_id, None);
    }

    #[test]
    fn test_app_config_with_onedrive() {
        let config = AppConfig {
            onedrive: Some(OneDriveConfig {
                client_id: Some("test-client-id".to_string()),
                tenant_id: Some("test-tenant-id".to_string()),
            }),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let onedrive = loaded.onedrive.expect("OneDrive config should be present");
        assert_eq!(onedrive.client_id, Some("test-client-id".to_string()));
        assert_eq!(onedrive.tenant_id, Some("test-tenant-id".to_string()));
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_sharepoint() {
        // SharePoint https:// URL が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(url.to_string())]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, url);
        // VirtualPath として復元できることも確認
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_onedrive() {
        // OneDrive https:// URL が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder";
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(url.to_string())]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, url);
        // VirtualPath として復元できることも確認
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::OneDrive {
                url: url.to_string()
            }
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_local() {
        // ローカルパスが TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let path = "C:\\Users\\foo\\Documents";
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(path.to_string())]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, path);
        assert_eq!(
            VirtualPath::from_string(&folders[0].path),
            VirtualPath::Physical(std::path::PathBuf::from(path))
        );
    }

    #[test]
    fn test_registered_folder_toml_roundtrip_unc() {
        // UNCパス（\\server\share）が TOML で正しく往復できることを確認する
        use crate::domain::virtual_path::VirtualPath;
        let path = r"\\server\share\folder";
        let config = AppConfig {
            registered_folders: Some(vec![RegisteredFolder::new(path.to_string())]),
            ..Default::default()
        };
        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        let folders = loaded
            .registered_folders
            .expect("registered_folders should be present");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, path);
        let vpath = VirtualPath::from_string(&folders[0].path);
        assert!(vpath.is_smb(), "UNC path should be recognized as SMB");
    }

    #[test]
    fn test_window_config_with_tabs() {
        let mut config = AppConfig::default();
        config.window.left_tabs = Some(vec!["C:\\".to_string(), "D:\\".to_string()]);
        config.window.left_active_tab_index = Some(1);
        config.window.right_tabs = Some(vec!["E:\\".to_string()]);
        config.window.right_active_tab_index = Some(0);

        let toml_str = toml::to_string(&config).expect("Failed to serialize");
        let loaded: AppConfig = toml::from_str(&toml_str).expect("Failed to deserialize");

        assert_eq!(loaded.window.left_tabs.as_ref().unwrap().len(), 2);
        assert_eq!(loaded.window.left_tabs.as_ref().unwrap()[0], "C:\\");
        assert_eq!(loaded.window.left_active_tab_index, Some(1));
        assert_eq!(loaded.window.right_tabs.as_ref().unwrap().len(), 1);
        assert_eq!(loaded.window.right_active_tab_index, Some(0));
    }
}
