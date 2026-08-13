use std::time::SystemTime;

/// SharePointサイト情報
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePointSite {
    pub id: String,           // Graph API site ID
    pub display_name: String, // サイト表示名
    pub web_url: String,      // SharePoint Web URL
}

/// SharePointドライブ情報
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePointDrive {
    pub id: String,         // Graph API drive ID
    pub name: String,       // ドライブ名 ("Documents" 等)
    pub drive_type: String, // "documentLibrary" 等
}

/// SharePointアイテム情報（ファイル/フォルダー）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePointItem {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub is_folder: bool,
    pub last_modified: Option<SystemTime>,
    pub web_url: Option<String>,
}
