use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use super::SharePointFileSystem;
use super::models::{GraphItem, GraphResponse};

/// SharePoint 共有リンク（/:f:/s/ 等）かどうかを判定する。
pub(super) fn is_sharing_url(url_str: &str) -> bool {
    // 共有リンクはパスに /:X:/s/ または /:X:/g/ のセグメントを含む
    url_str.contains("/:") && (url_str.contains(":/s/") || url_str.contains(":/g/"))
}

/// 共有リンクを Graph API の shares エンドポイント用に base64url エンコードする。
pub(super) fn encode_sharing_url(url: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(url.as_bytes());
    let encoded = encoded
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string();
    format!("u!{}", encoded)
}

/// SharePoint 共有リンクを解決してフォルダ内容を一覧する。
pub(super) async fn list_sharing_url_async(
    fs: &SharePointFileSystem,
    sharing_url: &str,
) -> Result<Vec<FileItem>, AppError> {
    log::debug!(
        "[SharePoint::list_sharing_url_async] sharing_url: {:?}",
        sharing_url
    );
    let share_id = encode_sharing_url(sharing_url);
    let token = fs.get_token()?;

    // 共有アイテムのメタデータ（webUrl）を取得する
    #[derive(serde::Deserialize)]
    struct SharedItem {
        #[serde(rename = "webUrl")]
        web_url: Option<String>,
    }

    let item_url = format!("{}/shares/{}/driveItem", fs.base_url, share_id);
    let response = fs
        .client
        .get(&item_url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Graph API error (driveItem): {}",
            err_body
        )));
    }

    let shared_item: SharedItem = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    let folder_web_url = shared_item
        .web_url
        .ok_or_else(|| AppError::SharePointError("Shared item has no webUrl".to_string()))?;
    log::debug!(
        "[SharePoint::list_sharing_url_async] folder_web_url: {:?}",
        folder_web_url
    );

    // 共有リンク → 解決済み URL をキャッシュに保存する（BackSpace による go_up 時に使用）
    if let Ok(mut cache) = fs.sharing_url_cache.write() {
        cache.insert(sharing_url.to_string(), folder_web_url.clone());
    }

    // 親ディレクトリ URL: SharePoint URL のパスの末尾セグメントを除去する
    let parent_url = {
        let vp = VirtualPath::from_string(&folder_web_url);
        vp.parent()
            .map(|p| p.display_path())
            .unwrap_or_else(|| folder_web_url.clone())
    };

    let mut items = Vec::new();
    items.push(FileItem::new(
        "..".to_string(),
        PathBuf::from(parent_url),
        FileType::ParentDir,
        0,
        None,
        0,
    ));

    // 子アイテムを取得する
    let children_url = format!("{}/shares/{}/driveItem/children", fs.base_url, share_id);
    let response = fs
        .client
        .get(&children_url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Graph API error (children): {}",
            err_body
        )));
    }

    let json: GraphResponse<GraphItem> = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    for gi in json.value {
        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
            .ok()
            .map(SystemTime::from);

        // webUrl があればそれをパスとして使用し、なければ親パスから構築する
        let child_path = if let Some(web_url) = gi.web_url {
            PathBuf::from(web_url)
        } else {
            PathBuf::from(format!("{}/{}", folder_web_url, gi.name))
        };

        items.push(FileItem::new(
            gi.name,
            child_path,
            file_type,
            gi.size,
            last_modified,
            0,
        ));
    }

    Ok(items)
}

/// パス文字列を (site_url, library_name_or_drive_id, item_path) に分割
///
/// 新形式: https:// URL → VirtualPath::parse_sharepoint_url_parts() で分割
/// 旧形式 (後方互換): site_url|drive_id|item_path のパイプ区切り
pub(super) fn parse_drive_path(path: &Path) -> (String, String, String) {
    let path_str = path.to_string_lossy();
    log::debug!("[SharePoint::parse_drive_path] input path: {:?}", path_str);

    // https:// 形式の SharePoint URL
    if path_str.starts_with("https://")
        && let Some((site_url, library, item_path)) =
            crate::domain::virtual_path::VirtualPath::parse_sharepoint_url_parts(&path_str)
    {
        log::debug!(
            "[SharePoint::parse_drive_path] parsed → site_url={:?}, library={:?}, item_path={:?}",
            site_url,
            library,
            item_path
        );
        return (site_url, library, item_path);
    }

    // 後方互換: パイプ区切り形式 (site_url|drive_id|item_path)
    let mut parts = path_str.splitn(3, '|');
    let site_url = parts.next().unwrap_or("").to_string();

    if let Some(drive_id) = parts.next() {
        let item_path = parts.next().unwrap_or("").to_string();
        (site_url, drive_id.to_string(), item_path.replace('\\', "/"))
    } else {
        let mut parts = path_str.splitn(2, '/');
        let drive_id = parts.next().unwrap_or("").to_string();
        let item_path = parts.next().unwrap_or("").to_string();
        (String::new(), drive_id, item_path.replace('\\', "/"))
    }
}

/// Graph API URL の `/drives/{id}/root:/{path}` 形式で使う `item_path` を
/// パーセントエンコードする。`parse_drive_path` がデコードした item_path を
/// API URL に埋め込む前に使用する。
pub(super) fn encode_item_path_for_api(item_path: &str) -> String {
    item_path
        .split('/')
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

pub(super) async fn resolve_drive_id_cached(
    fs: &SharePointFileSystem,
    site_url: &str,
    drive_id_or_name: &str,
) -> Result<String, AppError> {
    // IDっぽい形式（b!xxx のような形式や UUID形式）ならそのまま返す
    if drive_id_or_name.contains('!')
        || drive_id_or_name.len() == 36 && drive_id_or_name.contains('-')
    {
        return Ok(drive_id_or_name.to_string());
    }

    if site_url.is_empty() {
        return Ok(drive_id_or_name.to_string());
    }

    // Cache 検索
    {
        let cache = fs.drive_id_cache.read().unwrap();
        let key = (site_url.to_string(), drive_id_or_name.to_string());
        if let Some(id) = cache.get(&key) {
            return Ok(id.clone());
        }
    }

    let site_id = resolve_site_id(fs, site_url).await?;
    let drive_id = resolve_drive_id(fs, &site_id, drive_id_or_name).await?;

    // Cache 保存
    {
        let mut cache = fs.drive_id_cache.write().unwrap();
        let key = (site_url.to_string(), drive_id_or_name.to_string());
        cache.insert(key, drive_id.clone());
    }

    Ok(drive_id)
}

/// site_url (host/sites/name) から site_id を解決
pub(super) async fn resolve_site_id(
    fs: &SharePointFileSystem,
    site_url: &str,
) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let url = format!(
        "{}/sites/{}",
        fs.base_url,
        site_url.replacen('/', ":/", 1)
    );

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to resolve site: {}",
            err_body
        )));
    }

    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    json["id"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::SharePointError("Site ID not found in response".to_string()))
}

/// site_id と library_name から drive_id を解決
pub(super) async fn resolve_drive_id(
    fs: &SharePointFileSystem,
    site_id: &str,
    library_name: &str,
) -> Result<String, AppError> {
    use super::models::GraphDrive;

    let token = fs.get_token()?;
    let url = format!("{}/sites/{}/drives", fs.base_url, site_id);

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    let json: GraphResponse<GraphDrive> = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    let decoded_library_name = urlencoding::decode(library_name)
        .unwrap_or(std::borrow::Cow::Borrowed(library_name))
        .into_owned();

    let target_suffix = format!("/{}", decoded_library_name);

    json.value
        .iter()
        .find(|d| {
            let decoded_name = urlencoding::decode(&d.name)
                .unwrap_or(std::borrow::Cow::Borrowed(&d.name))
                .into_owned();

            if decoded_name == decoded_library_name {
                return true;
            }

            if let Some(web_url) = &d.web_url {
                let decoded_web_url = urlencoding::decode(web_url)
                    .unwrap_or(std::borrow::Cow::Borrowed(web_url))
                    .into_owned();
                if decoded_web_url.ends_with(&target_suffix) {
                    return true;
                }
            }
            false
        })
        .map(|d| d.id.clone())
        .ok_or_else(|| AppError::SharePointError(format!("Drive not found: {}", library_name)))
}

/// graph item id を解決
pub(super) async fn resolve_item_id(
    fs: &SharePointFileSystem,
    drive_id: &str,
    item_path: &str,
) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let url = if item_path.is_empty() {
        format!("{}/drives/{}/root", fs.base_url, drive_id)
    } else {
        format!(
            "{}/drives/{}/root:/{}",
            fs.base_url,
            drive_id,
            encode_item_path_for_api(item_path)
        )
    };

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to resolve item ID: {}",
            err_body
        )));
    }

    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    json["id"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::SharePointError("Item ID not found in response".to_string()))
}
