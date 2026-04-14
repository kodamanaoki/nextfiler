use super::*;
use crate::infrastructure::graph_api_utils;

#[test]
fn test_parse_consumer_onedrive_root() {
    let path = PathBuf::from("https://onedrive.live.com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_consumer_onedrive_subfolder() {
    let path = PathBuf::from("https://onedrive.live.com/Documents/folder");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "Documents/folder");
}

#[test]
fn test_parse_consumer_onedrive_with_personal_user_id() {
    // ブラウザの ?id= から展開された personal/{user_id}/{path} 形式
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    // personal/{user_id} はドライブコンテナのため除外し、Documents/Temp のみが item_path になる
    assert_eq!(item_path, "Documents/Temp");
}

#[test]
fn test_parse_consumer_onedrive_personal_root() {
    // personal/{user_id} のみ（アイテムなし）→ ドライブルート
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_root() {
    let path = PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_library_root() {
    // ライブラリルート（Documents フォルダ）のみの場合
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" はドライブルートに相当するため url_prefix に含まれ、item_path は空
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_subfolder() {
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" はドライブルートに相当するため url_prefix に含め、item_path から除外する
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder");
}

#[test]
fn test_parse_business_onedrive_nested_subfolder() {
    // ネストしたサブフォルダの場合
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/sub",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder/sub");
}

#[test]
fn test_build_onedrive_url_empty_path() {
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "");
    assert_eq!(url, "https://onedrive.live.com");
}

#[test]
fn test_build_onedrive_url_with_path() {
    let url =
        graph_api_utils::build_graph_url("https://onedrive.live.com", "Documents/folder");
    assert_eq!(url, "https://onedrive.live.com/Documents/folder");
}

#[test]
fn test_build_onedrive_url_business() {
    let url = graph_api_utils::build_graph_url(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com",
        "Documents/report.xlsx",
    );
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx"
    );
}

#[test]
fn test_parse_business_portal_url_my() {
    // ブラウザのポータル URL (https://tenant-my.sharepoint.com/my) はルートとして扱う
    let path = PathBuf::from("https://nkodamatest-my.sharepoint.com/my");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://nkodamatest-my.sharepoint.com");
    assert_eq!(item_path, "");
}
