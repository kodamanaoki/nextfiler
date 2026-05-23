use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use mockito::{Matcher, Server};
use std::path::{Path, PathBuf};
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

fn create_test_fs(url: &str) -> GoogleDriveFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            client_secret: None,
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        },
    ));
    auth_service.start_login(None).unwrap();
    GoogleDriveFileSystem::new(auth_service).with_base_url(url)
}

/// `resolve_existing_async` は実 Google Drive の最小応答 `{"files":[{"id":...}]}`
/// （fields=files(id) に対し name/mimeType を含まない）を正しく parse し、実 ID を返す。
/// DriveFile で受けると JSON parse error になるため #455 のレビュー指摘 P1 の回帰防止。
#[tokio::test]
async fn test_resolve_existing_async_minimal_id_response() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[{"id":"REAL_FILE_ID"}]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let result = fs
        .resolve_existing_async(Path::new("PARENT_ID"), "foo.txt")
        .await
        .expect("resolve_existing_async should succeed on minimal id response");

    assert_eq!(result, Some(PathBuf::from("REAL_FILE_ID")));
}

/// 同名が存在しない場合は `None` を返す。
#[tokio::test]
async fn test_resolve_existing_async_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let result = fs
        .resolve_existing_async(Path::new("PARENT_ID"), "missing.txt")
        .await
        .expect("resolve_existing_async should succeed on empty result");

    assert_eq!(result, None);
}

/// `create_dir_async` は作成したフォルダーの **実 ID** を返す（入れ子コピーの親伝播に必須）。
#[tokio::test]
async fn test_create_dir_async_returns_real_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(
            r#"{"id":"NEW_DIR_ID","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    // 親 ID 直下に "sub" を作成する想定（合成パス = PARENT_ID/sub）
    let created = fs
        .create_dir_async(Path::new("PARENT_ID").join("sub").as_path())
        .await
        .expect("create_dir_async should succeed");

    assert_eq!(created, PathBuf::from("NEW_DIR_ID"));
}
