use std::time::SystemTime;

/// OneDriveドライブ情報
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneDriveDrive {
    pub id: String,         // Graph API drive ID
    pub name: String,       // ドライブ名
    pub drive_type: String, // "personal" / "business" 等
}

/// OneDriveアイテム情報（ファイル/フォルダー）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneDriveItem {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub is_folder: bool,
    pub last_modified: Option<SystemTime>,
    pub web_url: Option<String>,
}
