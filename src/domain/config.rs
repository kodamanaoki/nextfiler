use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub window: WindowConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            window: WindowConfig::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WindowConfig {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_maximized: bool,
    pub is_dual_pane: bool,
    pub splitter_pos: f32,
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
            splitter_pos: 0.5,
        }
    }
}
