use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::file_system::FileType;
use mockito::{Matcher, Server};
use std::path::Path;
use std::sync::Arc;

struct DummyProvider;
impl AuthTokenProvider for DummyProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "dummy_token".to_string(),
            refresh_token: None,
            expires_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Err(AppError::AuthenticationError("Not supported".to_string()))
    }
}

struct DummyStorage;
impl TokenStorage for DummyStorage {
    fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
        Ok(())
    }
    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        Ok(None)
    }
    fn clear(&self) -> Result<(), AppError> {
        Ok(())
    }
}

fn create_test_fs(url: &str) -> BoxFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            // BYO 方式では Box のログインに client_secret が必須（is_ready() の前提）
            client_secret: Some("dummy_secret".to_string()),
            tenant_id: String::new(),
            scopes: vec![],
            service_type: ServiceType::Box,
        },
    ));
    auth_service.start_login(None).unwrap();
    BoxFileSystem::new(auth_service).with_base_url(url)
}

/// `extract_file_id` は仮想パス `box://{id}` からスキームを剥がし、裸 id はそのまま返す。
#[test]
fn test_extract_file_id_strips_scheme() {
    use super::api::extract_file_id;
    assert_eq!(extract_file_id(Path::new("box://12345")), "12345");
    // ナビゲーション経由の裸 id は no-op
    assert_eq!(extract_file_id(Path::new("12345")), "12345");
}

/// `list_children_async` はフォルダーアイテムを `FileItem` に変換し、folder/file を判別する。
#[tokio::test]
async fn test_list_children_async_maps_entries() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{
                "total_count": 2,
                "offset": 0,
                "limit": 1000,
                "entries": [
                    {"type":"folder","id":"11","name":"docs","size":0,"modified_at":"2024-01-02T03:04:05-08:00"},
                    {"type":"file","id":"22","name":"memo.txt","size":42,"modified_at":"2024-01-02T03:04:05-08:00"}
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let items = fs
        .list_children_async(Path::new("0"))
        .await
        .expect("list_children_async should succeed");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].size, 42);
    assert_eq!(items[1].path, std::path::PathBuf::from("box://22"));
}

/// `total_count` がページ件数を超える場合は offset を進めて全ページ収集する。
#[tokio::test]
async fn test_list_children_async_paginates() {
    let mut server = Server::new_async().await;
    let _p0 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create_async()
        .await;
    let _p1 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=1".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":1,"limit":1,"entries":[{"type":"file","id":"2","name":"b"}]}"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let items = fs
        .list_children_async(Path::new("0"))
        .await
        .expect("pagination should collect all pages");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a");
    assert_eq!(items[1].name, "b");
}

/// `get_entry_async` はまず `/folders/{id}` を引く（フォルダーの場合）。
#[tokio::test]
async fn test_get_entry_async_folder() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_entry_async(Path::new("box://11"))
        .await
        .expect("get_entry_async should succeed for folder");
    assert_eq!(item.name, "docs");
    assert_eq!(item.file_type, FileType::Directory);
}

/// `/folders/{id}` が 404 のときは `/files/{id}` にフォールバックして取得する。
#[tokio::test]
async fn test_get_entry_async_file_fallback() {
    let mut server = Server::new_async().await;
    let _folder = server
        .mock("GET", Matcher::Regex(r"^/folders/22".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _file = server
        .mock("GET", Matcher::Regex(r"^/files/22".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"22","name":"memo.txt","size":7}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_entry_async(Path::new("box://22"))
        .await
        .expect("get_entry_async should fall back to /files");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
}

/// `open_read` は `box://{id}` を裸 id に正規化して `/files/{id}/content` をダウンロードする。
#[test]
fn test_open_read_strips_box_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC/content".to_string()))
        .with_status(200)
        .with_body("hello box")
        .create();

    let fs = create_test_fs(&server.url());
    let mut reader = fs
        .open_read(Path::new("box://ABC"))
        .expect("open_read should normalize box:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello box");
    m.assert();
}

/// 単一セグメントの Box パスに対し、親フォルダー情報を補完して 2 セグメントのチェーンにする。
#[test]
fn test_resolve_virtual_path_fills_parent_chain() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"11","name":"docs","parent":{"id":"0","name":"All Files"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(segments.len(), 2);
            // 親はルート(0) なので表示名は "Box" に正規化される
            assert_eq!(segments[0], ("0".to_string(), "Box".to_string()));
            assert_eq!(segments[1], ("11".to_string(), "docs".to_string()));
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}
