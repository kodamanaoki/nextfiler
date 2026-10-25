use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType};
use crate::domain::file_system::{FileSystem, WebOpenableFileSystem, WritableFileSystem};
use crate::domain::fs_boundary_path::join_child;
use crate::infrastructure::graph_api_utils;
use crate::tests::mocks::cloud_auth_mock::{
    auth_service_refreshing, auth_service_with_provider, auth_service_with_token,
};
use mockito::{Matcher, Server};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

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
    // ブラウザーの ?id= から展開された personal/{user_id}/{path} 形式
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
    // ライブラリルート（Documents フォルダー）のみの場合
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
    // ネストしたサブフォルダーの場合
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
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "Documents/folder");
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
    // ブラウザーのポータル URL (https://tenant-my.sharepoint.com/my) はルートとして扱う
    let path = PathBuf::from("https://contoso-my.sharepoint.com/my");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://contoso-my.sharepoint.com");
    assert_eq!(item_path, "");
}

// ─── テスト用スタブ ───────────────────────────────────────────────────────

fn create_test_fs(url: &str, drive_type: OneDriveType) -> OneDriveFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::OneDrivePersonal);
    OneDriveFileSystem::new(auth_service, drive_type).with_base_url(url)
}

// ─── Consumer エンドポイントテスト ────────────────────────────────────────

// Consumer OneDrive のルートを一覧すると /me/drive/root/children を呼び、
// 戻り値アイテムのパスが onedrive.live.com ドメインになること
#[tokio::test]
async fn test_list_directory_consumer_root() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "Documents",
                        "size": 0,
                        "folder": {},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/Documents"
                    },
                    {
                        "name": "photo.jpg",
                        "size": 2048,
                        "lastModifiedDateTime": "2026-02-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/photo.jpg"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    // ルートなので ".." なし
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "Documents");
    assert!(items[0].is_dir(), "folder フィールドあり → Directory");
    assert!(
        items[0]
            .path
            .to_string_lossy()
            .contains("onedrive.live.com"),
        "Consumer アイテムのパスは onedrive.live.com ドメイン: {:?}",
        items[0].path
    );
    assert_eq!(items[1].name, "photo.jpg");
    assert!(!items[1].is_dir(), "folder フィールドなし → File");
    _mock.assert_async().await;
}

// ─── Business エンドポイントテスト ───────────────────────────────────────

// Business OneDrive のサブフォルダーを一覧すると /me/drive/root:/path:/children を呼び、
// 戻り値アイテムのパスが sharepoint.com ドメインになること
#[tokio::test]
async fn test_list_directory_business_subfolder() {
    let mut server = Server::new_async().await;

    // parse_onedrive_path の結果: url_prefix = ".../Documents", item_path = "work"
    // → API URL: /me/drive/root:/work:/children
    let _mock = server
        .mock("GET", "/me/drive/root:/work:/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "report.xlsx",
                        "size": 4096,
                        "lastModifiedDateTime": "2026-03-01T00:00:00Z",
                        "webUrl": "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work/report.xlsx"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work");
    let items = fs.list_directory_async(&path).await.unwrap();

    // ".." + report.xlsx
    assert_eq!(items.len(), 2, "親ディレクトリエントリ + 1ファイル");
    assert_eq!(items[0].name, "..");
    assert_eq!(items[1].name, "report.xlsx");
    assert!(
        items[1]
            .path
            .to_string_lossy()
            .contains("contoso-my.sharepoint.com"),
        "Business アイテムのパスは sharepoint.com ドメイン: {:?}",
        items[1].path
    );
    _mock.assert_async().await;
}

// ─── トークン自動リフレッシュテスト ─────────────────────────────────────

/// 初期トークンの有効期限を 5 分後にして `needs_refresh()` を true にする。これで
/// 最初の HTTP 送信の前に自動リフレッシュが走り、`refreshed_token` で要求が出る。
fn create_test_fs_refreshable(url: &str) -> OneDriveFileSystem {
    let auth_service = auth_service_refreshing(
        "initial_token",
        Duration::from_secs(300),
        "refreshed_token",
        ServiceType::OneDrivePersonal,
    );
    OneDriveFileSystem::new(auth_service, OneDriveType::Personal).with_base_url(url)
}

// アクセストークンが有効期限切れ近い（needs_refresh=true）場合、
// AuthService が自動リフレッシュし、新しいトークンで HTTP リクエストすること
#[tokio::test]
async fn test_list_directory_auto_token_refresh() {
    let mut server = Server::new_async().await;

    // 期限切れ近いトークン（initial_token）では呼ばれず、リフレッシュ後のトークンで呼ばれる
    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .create_async()
        .await;

    let fs = create_test_fs_refreshable(&server.url());
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_ok(), "リフレッシュ後のトークンで成功するべき");
    _mock.assert_async().await;
}

// ─── リフレッシュトークンなし → 認証エラーテスト ──────────────────────

struct NoRefreshTokenProvider;
impl AuthTokenProvider for NoRefreshTokenProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "expiring_token".to_string(),
            refresh_token: None, // リフレッシュトークンなし
            expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        unreachable!("refresh_token が None のため呼ばれるべきでない")
    }
}

// リフレッシュトークンが存在しない状態でトークン期限切れ近い場合、
// AuthenticationError が返ること
#[tokio::test]
async fn test_list_directory_no_refresh_token_returns_auth_error() {
    let auth_service = auth_service_with_provider(
        Arc::new(NoRefreshTokenProvider),
        ServiceType::OneDrivePersonal,
    );
    let fs = OneDriveFileSystem::new(auth_service, OneDriveType::Personal)
        .with_base_url("http://localhost:1");

    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err());
    match result {
        Err(AppError::AuthenticationError(msg)) => {
            assert!(
                !msg.to_string().is_empty(),
                "エラーメッセージが存在するべき"
            );
        }
        other => panic!("AuthenticationError を期待したが: {:?}", other),
    }
}

// ─── アイテム型変換テスト ─────────────────────────────────────────────────

// folder フィールドあり → Directory、なし → File、
// package フィールドのみ（OneNote 等）→ folder なしのため File として扱われること
#[tokio::test]
async fn test_list_directory_item_type_conversion() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "MyFolder",
                        "size": 0,
                        "folder": {"childCount": 3},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z"
                    },
                    {
                        "name": "document.docx",
                        "size": 1024,
                        "lastModifiedDateTime": "2026-01-02T00:00:00Z"
                    },
                    {
                        "name": "Notebook.one",
                        "size": 0,
                        "package": {"type": "oneNote"},
                        "lastModifiedDateTime": "2026-01-03T00:00:00Z"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    assert_eq!(items.len(), 3);

    assert_eq!(items[0].name, "MyFolder");
    assert!(items[0].is_dir(), "folder フィールドあり → Directory");

    assert_eq!(items[1].name, "document.docx");
    assert!(!items[1].is_dir(), "folder フィールドなし → File");

    // package のみで folder フィールドなし → 現在の実装では File として扱われる
    assert_eq!(items[2].name, "Notebook.one");
    assert!(
        !items[2].is_dir(),
        "package のみ → folder フィールドなしのため File として扱われる（現在の実装の動作）"
    );

    _mock.assert_async().await;
}

// ─── 作成日時（#1748）─────────────────────────────────────────────────────

/// 一覧が `createdDateTime` を `FileItem::created` へ載せ、**更新日時とは別々に**解決すること。
///
/// `$select` を付けていないため driveItem の既定プロパティとして返る。フィクスチャは
/// 作成日時 ≠ 更新日時にしてある——同値だと `created := last_modified` の取り違えが
/// 値の一致で緑になる。
#[tokio::test]
async fn list_directory_supplies_created_time_separately_from_modified() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "document.docx",
                        "size": 1024,
                        "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                        "createdDateTime": "2025-11-05T09:02:03Z"
                    },
                    {
                        "name": "legacy.txt",
                        "size": 1,
                        "lastModifiedDateTime": "2026-01-02T03:04:05Z"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let items = fs
        .list_directory_async(&PathBuf::from("https://onedrive.live.com"))
        .await
        .unwrap();

    assert_eq!(
        items[0].created,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_762_333_323)),
        "createdDateTime を作成日時として載せるべき"
    );
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_323_045)),
        "更新日時は従来どおり lastModifiedDateTime"
    );
    assert_ne!(
        items[0].created, items[0].last_modified,
        "作成日時と更新日時は別々に解決すべき"
    );
    assert_eq!(
        items[1].created, None,
        "createdDateTime を返さない項目は None のまま（列は `----`）"
    );

    _mock.assert_async().await;
}

// ─── 429 レート制限テスト ─────────────────────────────────────────────────

// 429 Too Many Requests レスポンス時はエラーを返すこと
// （現在の実装には Retry-After を尊重した自動リトライは未実装）
#[tokio::test]
async fn test_list_directory_429_returns_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(429)
        .with_header("Retry-After", "60")
        .with_body("Too Many Requests")
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err(), "429 はエラーを返すべき");
    match result {
        Err(AppError::OneDriveError(msg)) => {
            assert!(
                msg.contains("Graph API error"),
                "エラーメッセージに 'Graph API error' を含むべき: {}",
                msg
            );
        }
        other => panic!("OneDriveError を期待したが: {:?}", other),
    }
    _mock.assert_async().await;
}

// ─── 新規ファイル作成（#1077）─────────────────────────────────────────────

// 空ファイル作成の PUT に `Content-Length: 0` が付くこと。
//
// reqwest 0.13 / hyper 1.9 は長さ 0 のボディに `Content-Length` も
// `Transfer-Encoding: chunked` も付けないため、明示しないと Graph の前段（IIS）が
// 411 Length Required で拒否し、新規ファイル作成が必ず失敗する（#1077）。
// ヘッダーが欠けると mock が不一致になり `assert_async()` が落ちる＝回帰を検出できる。
//
// `create_file_async` は `GraphFileSystem` の汎用 body なので、この検証は
// OneDrive と SharePoint の両方をカバーする。
#[tokio::test]
async fn test_create_file_sends_content_length_zero() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/me/drive/root:/Documents/New%20File:/content")
        .match_query(mockito::Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .match_header("authorization", "Bearer dummy_token")
        .match_header("content-length", "0")
        .with_status(201)
        .with_body(
            r#"{
                "name": "New File",
                "size": 0,
                "lastModifiedDateTime": "2026-07-28T00:00:00Z",
                "webUrl": "https://onedrive.live.com/Documents/New File"
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let parent = PathBuf::from("https://onedrive.live.com/Documents");
    let created = fs.create_file_async(&parent, "New File").await.unwrap();

    assert_eq!(
        created,
        PathBuf::from("https://onedrive.live.com/Documents/New%20File"),
        "作成した項目のパスを返すこと"
    );
    _mock.assert_async().await;
}

/// #2627: content PUT の `conflictBehavior=fail` は個人用でも 409 `nameAlreadyExists` になる
/// （実測 2026-10-13）。`supports_conflict_behavior` が false の Personal でも `create_file` が
/// fail を付け、409 を `AlreadyExists` にすること（宣言を見て付けなくなる退行で落ちる）。
#[tokio::test]
async fn create_file_on_personal_maps_name_already_exists() {
    let mut server = Server::new_async().await;

    let mock = server
        .mock("PUT", "/me/drive/root:/Documents/New%20File:/content")
        .match_query(mockito::Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .match_header("content-length", "0")
        .with_status(409)
        .with_body(r#"{"error":{"code":"nameAlreadyExists","message":"The specified item name already exists."}}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let parent = PathBuf::from("https://onedrive.live.com/Documents");
    let err = fs.create_file_async(&parent, "New File").await.unwrap_err();

    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    mock.assert_async().await;
}

// ─── クエリ付きロケーションの直下（#1804）─────────────────────────────────

/// OneDrive 個人用サイトのクエリ付き URL。`?role=personal` は場所の接尾辞で、名前でも
/// セグメントでもない（#1795）。共有リンク（`?e=…`）でも同じ形になる。
const QUERY_BEARING_DIR: &str =
    "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal";

/// 直下の項目の存在確認が、**その項目**を見に行くこと（#1804）。
///
/// `join_child` がクエリの後ろへ子を足していたころは、`url::Url` から見て
/// `role=personal/New File` がまるごとクエリの値だったので item_path から子が消え、Graph へは
/// **宛先フォルダー自身**の URL が飛んでいた。フォルダーは実在しディレクトリなので:
///
/// - copy / move の上書き可否（#1102）が、実際の宛先ファイルではなく親フォルダーの状態で決まる。
/// - 新規作成の一意名解決（`resolve_unique_name`）は `New File`, `New File (2)`, … の**どの
///   候補でも「既にある」**と答える。あのループには上限が無いので、1 周ごとに Graph へ 1 往復
///   しながら永遠に回る。
///
/// フォルダー自身のモックを `expect(0)` で置いてあるのが要点——「子の URL を叩いたか」だけでなく
/// **「フォルダーを見に行っていないか」**を測る。
///
/// 2 つの消費者を両方通す。`get_item_async` は copy / move が上書き可否のために呼ぶ入口
/// （`join_child(dest, &item_name)` の結果をそのまま渡す）、`exists_async` は
/// `unique_name::name_exists` が最後に落ちる先。同じ `resolve_context` を通るが、**どちらが
/// 壊れていたかを言えるように別々に測る**。
#[tokio::test]
async fn existence_check_under_a_query_bearing_dir_looks_at_the_child() {
    let mut server = Server::new_async().await;

    let mock_child = server
        .mock("GET", "/me/drive/root:/My%20Work/New%20File")
        .with_status(404)
        .expect(2)
        .create_async()
        .await;
    // 子が消えると叩かれる URL（フォルダー自身）。**実在するディレクトリとして完全な応答**を
    // 返すことが要点——欠けた JSON にすると、壊れていても「デシリアライズ失敗」で `Err` になり、
    // 「子を見ている」と区別が付かないまま緑になる。
    let mock_dir = server
        .mock("GET", "/me/drive/root:/My%20Work")
        .with_status(200)
        .with_body(
            r#"{
                "id": "dir1",
                "name": "My Work",
                "size": 0,
                "lastModifiedDateTime": "2026-08-01T00:00:00Z",
                "folder": {"childCount": 0}
            }"#,
        )
        .expect(0)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let target = join_child(Path::new(QUERY_BEARING_DIR), "New File");

    // copy / move の上書き可否（#1102）はこの戻り値で決まる。フォルダー自身を見ていると
    // 「実在するディレクトリ」が返り、宛先ファイルの有無と無関係に判定される。
    assert!(
        fs.get_item_async(&target).await.is_err(),
        "存在しない子の項目情報が取れている（宛先フォルダー自身を見ている）: {target:?}"
    );
    // 一意名解決（`unique_name::name_exists`）が最後に落ちる先。
    assert!(
        !fs.exists_async(&target).await.unwrap(),
        "存在しない子を「ある」と答えている（宛先フォルダー自身を見ている）: {target:?}"
    );
    mock_child.assert_async().await;
    mock_dir.assert_async().await;
}

/// `try_exists` は `exists_async` 同様 404 を「確かに無い」に写す（#2139）。
///
/// `try_exists` / `exists` は同期メソッドで内部が `block_on_async` のため、`#[tokio::test]`
/// の current-thread ランタイム上で直接呼ぶとドライバを塞ぐ。同期テスト＋同期 `Server::new()`
/// で書く（本ファイル `test_personal_document_url_uses_docs_live_net` 付近のコメントを参照）。
#[test]
fn try_exists_reports_404_as_false() {
    let mut server = Server::new();
    let mock = server
        .mock("GET", "/me/drive/root:/a.txt")
        .with_status(404)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    assert!(
        !fs.try_exists(Path::new("https://onedrive.live.com/a.txt"))
            .unwrap()
    );
    mock.assert();
}

/// 404 以外の失敗は `Err` のまま上げ、`exists` はそれを `false` に畳む（#2139）。
#[test]
fn try_exists_propagates_a_500_and_exists_folds_it() {
    let mut server = Server::new();
    let mock = server
        .mock("GET", "/me/drive/root:/a.txt")
        .with_status(500)
        .with_body("internal server error")
        .expect(2)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let result = fs.try_exists(Path::new("https://onedrive.live.com/a.txt"));
    assert!(result.is_err(), "{result:?}");
    assert!(!fs.exists(Path::new("https://onedrive.live.com/a.txt")));
    mock.assert();
}

/// クエリ付きロケーションの直下にフォルダーを作ると、**そのフォルダーの下**へ作られること
/// （#1804 / #1855）。
///
/// `create_dir` は親と名前を**分かれたまま**受ける（#1855）ので、`split_child` による割り戻しは
/// もう通らない。それでもこのテストを残すのは、クエリを持つ親がそのまま `resolve_context` へ
/// 渡ることを固定するため——ここが素の `Path` 経由に戻ると、`?role=personal` が項目パスへ
/// 紛れ込んで Graph が別の場所を見る（#1793 の共有リンクではトークンごと落ちる）。
///
/// 測るのは綴りではなく**実体がどこにできるか**＝POST の URL とボディの `name`。戻り値のほうは
/// `join_child` と同じ規則で組まれること（子はクエリの**手前**）を併せて見る。
///
/// `create_dir` は同期メソッドで内部が `block_on_async` なので、current-thread ランタイム上で
/// 直接呼ぶとドライバを塞ぐ。本番同様に `spawn_blocking` から実行する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_dir_under_a_query_bearing_dir_targets_that_dir() {
    let mut server = Server::new_async().await;

    let mock_create = server
        .mock("POST", "/me/drive/root:/My%20Work:/children")
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "name": "NewFolder",
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        })))
        .with_status(201)
        .create_async()
        .await;

    let url = server.url();
    let created = tokio::task::spawn_blocking(move || {
        let fs = create_test_fs(&url, OneDriveType::Business);
        WritableFileSystem::create_dir(&fs, Path::new(QUERY_BEARING_DIR), "NewFolder", None)
    })
    .await
    .expect("blocking task should not panic")
    .expect("create_dir should succeed");

    assert_eq!(
        created,
        join_child(Path::new(QUERY_BEARING_DIR), "NewFolder"),
        "作成した項目のパス（Undo の `created`）は `join_child` の規則で組まれる＝子はクエリの手前"
    );
    mock_create.assert_async().await;
}

// ─── 外部オープン用 URL（#857 / #858）─────────────────────────────────────

// Business の外部オープン用 URL は API 往復なしで**項目パスそのもの**（ドキュメントの直リンク）。
// Office 用・ブラウザー用とも同じ URL でよい。
//
// Graph の `webUrl` フィールドは使わない。テナント設定次第で
// `…/_layouts/15/Doc.aspx?sourcedoc={GUID}&…` という Web ビューアー URL を返すことがあり、
// Office URI（`ofe|u|`）は直リンクしか受け付けないため実機で開けなかった。
#[test]
fn test_business_urls_are_the_item_path_itself() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    let url = "https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx";
    assert_eq!(fs.document_url(&PathBuf::from(url)).unwrap(), url);
    assert_eq!(fs.browser_url(&PathBuf::from(url)).unwrap(), url);
}

// http(s) でないパスは外部オープンに使えないためエラーにする
// （空文字や内部表現を Office URI へ埋め込むと不可解な起動失敗になる）。
#[test]
fn test_business_urls_reject_non_http_path() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    for p in ["", r"C:\tmp\a.xlsx", "onedrive-root://"] {
        assert!(
            fs.document_url(&PathBuf::from(p)).is_err(),
            "{p} は Web URL ではない"
        );
        assert!(
            fs.browser_url(&PathBuf::from(p)).is_err(),
            "{p} は Web URL ではない"
        );
    }
}

// Business は項目パスが実在の SharePoint URL なので外部オープン能力（#857）を宣言する。
// これが None だと実行（Enter / ダブルクリック）が無反応になる。
#[test]
fn test_business_declares_web_openable_capability() {
    use crate::domain::FileSystem;
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    assert!(fs.as_web_openable().is_some());
    assert!(
        fs.as_shell_actionable().is_none(),
        "OS シェルでは直接実行できないため None のままであるべき"
    );
}

// ─── 個人用 OneDrive の直リンク（#858）───────────────────────────────────

// CID は実機で確定した**小文字 16 進**へ揃える。アイテム ID 由来だと
// `155619F8C0A76AC3!123` のように大文字＋サフィックス付きで来るため、`!` 以降を落として
// 小文字化する。16 進以外（Business のドライブ ID 等）は CID ではないので弾く。
#[test]
fn test_normalize_cid() {
    assert_eq!(
        normalize_cid("155619F8C0A76AC3!123").as_deref(),
        Some("155619f8c0a76ac3")
    );
    assert_eq!(
        normalize_cid("155619f8c0a76ac3").as_deref(),
        Some("155619f8c0a76ac3")
    );
    // Business のドライブ ID。`!` で切るだけだと "b" が 16 進として通ってしまうため、
    // 長さでも弾いていることを押さえる。
    assert_eq!(normalize_cid("b!x-9Zk2QWEQ").as_deref(), None);
    assert_eq!(normalize_cid("").as_deref(), None);
}

// `/me/drive` の `id` が CID として読めないときのフォールバック経路。
#[test]
fn test_cid_from_web_url() {
    assert_eq!(
        cid_from_web_url("https://onedrive.live.com/?cid=155619F8C0A76AC3").as_deref(),
        Some("155619f8c0a76ac3")
    );
    assert_eq!(
        cid_from_web_url("https://onedrive.live.com/").as_deref(),
        None
    );
}

// 個人用の Office 直リンクは `https://d.docs.live.net/{CID}/{item_path}`。
//
// パス部の組み立ては項目パスと同じ `build_graph_url` なので、非 ASCII のフォルダー名は
// Excel の「パスのコピー」が返す URL とバイト単位で一致する（"ドキュメント" →
// `%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88`）。
// 注: `document_url` / `browser_url` は同期メソッドで内部が `block_on_async` のため、
// `#[tokio::test]` の中で呼ぶとランタイムの二重駆動でハングする。同期テスト＋同期
// `Server::new()` で書くこと。
#[test]
fn test_personal_document_url_uses_docs_live_net() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"155619f8c0a76ac3","webUrl":"https://onedrive.live.com/?cid=155619f8c0a76ac3"}"#)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .document_url(&PathBuf::from(
            "https://onedrive.live.com/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88/Book.xlsx",
        ))
        .unwrap();

    assert_eq!(
        url,
        "https://d.docs.live.net/155619f8c0a76ac3/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88/Book.xlsx"
    );
    drive.assert();
}

// CID はログイン中不変なので、2 回目以降は `/me/drive` を叩き直さない。
// 実行のたびに往復すると UI スレッドが毎回待たされる。
#[test]
fn test_personal_cid_is_cached_across_calls() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"155619f8c0a76ac3"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com/Documents/Book.xlsx");
    let first = fs.document_url(&path).unwrap();
    let second = fs.document_url(&path).unwrap();

    assert_eq!(first, second);
    drive.assert();
}

// `/me/drive` の `id` が CID として読めなければ、同じ応答の `webUrl` の `cid=` を使う。
#[test]
fn test_personal_cid_falls_back_to_web_url() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"id":"b!not-a-cid","webUrl":"https://onedrive.live.com/?cid=155619F8C0A76AC3"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .document_url(&PathBuf::from("https://onedrive.live.com/Book.xlsx"))
        .unwrap();

    assert_eq!(url, "https://d.docs.live.net/155619f8c0a76ac3/Book.xlsx");
    drive.assert();
}

// ドライブルート自身には開くべきドキュメントが無い。CID を取りに行く前に弾く。
#[test]
fn test_personal_document_url_rejects_drive_root() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    assert!(
        fs.document_url(&PathBuf::from("https://onedrive.live.com"))
            .is_err()
    );
}

// ブラウザー用は Graph の `webUrl`（実 URL）。`d.docs.live.net` の直リンクはブラウザーで
// 開くと認証を求められるため流用できない。
#[test]
fn test_personal_browser_url_uses_graph_web_url() {
    let mut server = Server::new();
    let item = server
        .mock("GET", "/me/drive/root:/Documents/Book.xlsx")
        .match_query(mockito::Matcher::UrlEncoded(
            "select".into(),
            "id,webUrl".into(),
        ))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"id":"155619F8C0A76AC3!123","webUrl":"https://onedrive.live.com/?cid=155619f8c0a76ac3&id=155619F8C0A76AC3%21123"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .browser_url(&PathBuf::from(
            "https://onedrive.live.com/Documents/Book.xlsx",
        ))
        .unwrap();

    assert_eq!(
        url,
        "https://onedrive.live.com/?cid=155619f8c0a76ac3&id=155619F8C0A76AC3%21123"
    );
    item.assert();
}

// 個人用 OneDrive も能力を宣言する（#858）。
//
// #857 では項目パス `https://onedrive.live.com/{path}` が内部 locator でしかないため
// 能力ごと非公開にして実行を無反応にしていた。#858 で CID から `d.docs.live.net` の
// 直リンクを、ブラウザー用には Graph の `webUrl` を用意したのでガードを外す。
#[test]
fn test_personal_declares_web_openable_capability() {
    use crate::domain::FileSystem;
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    assert!(fs.as_web_openable().is_some());
}

// -----------------------------------------------------------------------
// #1102: `@microsoft.graph.conflictBehavior` は OneDrive Consumer では非対応
//
// Graph のドキュメントに「The conflictBehavior parameter isn't supported for
// OneDrive Consumer.」と明記されている。上書きを選ばれても `replace` を渡す意味が
// 無く、投げれば `nameAlreadyExists` になるので、手前で理由の分かるエラーにする。
// -----------------------------------------------------------------------

#[test]
fn test_personal_does_not_support_conflict_behavior() {
    assert!(!OneDriveProvider::new(OneDriveType::Personal).supports_conflict_behavior());
    assert!(OneDriveProvider::new(OneDriveType::Business).supports_conflict_behavior());
}

#[test]
fn test_personal_overwrite_copy_is_unsupported() {
    use crate::domain::FileSystem;
    use crate::domain::error::AppError;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    let src = PathBuf::from("https://onedrive.live.com/Documents/a.txt");
    let dest = PathBuf::from("https://onedrive.live.com/Backup");

    // 宛先に同名ファイルがある（フォルダーではない＝落ちる理由は Personal である一点）
    let _target = server
        .mock("GET", "/me/drive/root:/Backup/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id":"existing","name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}"#,
        )
        .create();
    let no_copy = server
        .mock("POST", mockito::Matcher::Regex(r"/copy".to_string()))
        .with_status(202)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        &dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "a.txt"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_copy.assert();
}

/// 移動も同じ判定を通る（#1124）。個人用 OneDrive では `conflictBehavior` 自体が
/// 使えないので、上書きを選ばれても PATCH を投げる前に止める。
#[test]
fn test_personal_overwrite_move_is_unsupported() {
    use crate::domain::FileSystem;
    use crate::domain::error::AppError;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    let src = PathBuf::from("https://onedrive.live.com/Documents/a.txt");
    let dest = PathBuf::from("https://onedrive.live.com/Backup");

    // 宛先に同名ファイルがある（フォルダーではない＝落ちる理由は Personal である一点）
    let _target = server
        .mock("GET", "/me/drive/root:/Backup/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id":"existing","name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}"#,
        )
        .create();
    // 宛先 id も引けるようにしておく（ガードを外すと PATCH まで到達する状態にして
    // はじめて `no_patch` が証拠になる）。
    let _dest_id = server
        .mock("GET", "/me/drive/root:/Backup")
        .with_status(200)
        .with_body(r#"{"id":"backup_id"}"#)
        .create();
    let no_patch = server
        .mock("PATCH", mockito::Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        &dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "a.txt"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_patch.assert();
}

// ─── サーバーサイド検索の能力境界（#1301）────────────────────────────────

/// **共有リンクを起点にした検索は引き受けない。**
///
/// 共有リンク（`1drv.ms` / `/:f:/g/`）の列挙は `list_sharing_url` という別経路で解決して
/// いて、`resolve_context` はこれらの URL を site/drive へ解けない。引き受けてしまうと、
/// 列挙は開けるのに検索だけがエラーになる。走査へ譲れば列挙側の解決がそのまま効く。
#[test]
fn search_capability_declines_sharing_link_bases() {
    use crate::domain::file_system::SearchableFileSystem;
    use crate::domain::virtual_path::SearchQuery;

    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    let q = SearchQuery::new("report");
    assert!(
        fs.supports_search(Path::new("https://onedrive.live.com/Documents/Work"), &q),
        "通常のフォルダー起点は引き受けるべき"
    );
    assert!(
        !fs.supports_search(Path::new("https://1drv.ms/f/c/abc123"), &q),
        "個人用の短縮共有リンクは引き受けないべき"
    );
    assert!(
        !fs.supports_search(
            Path::new("https://contoso-my.sharepoint.com/:f:/g/personal/u/AbC"),
            &q
        ),
        "Business の共有リンクも引き受けないべき"
    );
    assert!(
        fs.supports_search(
            Path::new("https://onedrive.live.com/Documents/1drv.ms/Sub"),
            &q
        ),
        "`1drv.ms` という名前のフォルダーは短縮共有リンクではない（PR #1814 レビュー P2）"
    );
}

/// **FS 境界の共有リンク判定はドメインと同じ綴りを指す**（PR #1814 レビュー P2）。
///
/// この述語は `list_directory` を `/shares/{id}` 経路へ振り分け、`resolve_canonical_path` と
/// `supports_search` も決める。ドメインの [`VirtualPath::is_sharepoint_sharing_url`] と食い違うと、
/// ドメインが「通常の項目」と読む URL を FS が共有リンクとして API へ投げる——`1drv.ms` は
/// 項目名として実在しうる綴りなので、部分文字列判定のままだとその食い違いが起きる。
///
/// **両者が一致することを直に固定する**（片方だけ直したときに落ちるのがこのテスト）。
#[test]
fn the_fs_sharing_url_predicate_agrees_with_the_domain_one() {
    use crate::domain::virtual_path::VirtualPath;

    for (url, expected) in [
        ("https://1drv.ms/f/c/abc123", true),
        (
            "https://contoso-my.sharepoint.com/:f:/g/personal/u/AbC?e=z",
            true,
        ),
        // `1drv.ms` という名前のフォルダー / クエリの値は共有リンクではない。
        ("https://onedrive.live.com/Documents/1drv.ms/Sub", false),
        ("https://onedrive.live.com/Documents/Sub?src=1drv.ms", false),
        ("https://onedrive.live.com/Documents/Work", false),
    ] {
        assert_eq!(
            super::is_sharing_url_impl(url),
            expected,
            "FS 境界の判定: {url}"
        );
        assert_eq!(
            VirtualPath::is_sharepoint_sharing_url(url),
            expected,
            "ドメインの判定（FS と一致すること）: {url}"
        );
    }
}

// ─── 削除の失敗とごみ箱からの復元（#2713）────────────────────────────────

fn od_path(rel: &str) -> PathBuf {
    PathBuf::from(format!("https://onedrive.live.com/{rel}"))
}

fn mock_id_get(server: &mut Server, item: &str, id: Option<&str>, expect: usize) -> mockito::Mock {
    let m = server
        .mock("GET", format!("/me/drive/root:/{item}").as_str())
        .match_query(Matcher::Any)
        .expect(expect);
    match id {
        Some(id) => m
            .with_status(200)
            .with_body(format!(r#"{{"id":"{id}"}}"#))
            .create(),
        None => m
            .with_status(404)
            .with_body(r#"{"error":{"code":"itemNotFound"}}"#)
            .create(),
    }
}

/// 個人用の削除が返す鍵（`{id}|{元の親の id}|{削除時の item_path}`）。
const KEY_A: &str = "ID1|ROOT|a.txt";

/// 元の親（ドライブのルート `ROOT`）が元の場所（ルート）に居る。
fn mock_root_live(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", "/me/drive/root")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ROOT"}"#)
        .create()
}

fn restore_item(
    fs: &OneDriveFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: od_path("a.txt"),
            trash: PathBuf::from(KEY_A),
        }],
        None,
        None,
        None,
    )
}

/// DELETE の非成功は成功扱いにしない。落ちる条件: 失敗をログに出すだけで `Ok` を返す旧実装。
#[test]
fn delete_failure_is_reported() {
    let mut server = Server::new();
    let _d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(403)
        .with_body(r#"{"error":{"code":"accessDenied"}}"#)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    assert!(
        fs.delete_items(&[od_path("a.txt")], None, None, None, None)
            .is_err()
    );
    let (outcome, result) = fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None);
    assert!(result.is_err());
    assert!(outcome.deleted.is_empty());
}

#[test]
fn delete_stops_at_first_failure_keeps_progress() {
    let mut server = Server::new();
    let _a = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .create();
    let _b = server
        .mock("DELETE", "/me/drive/root:/b.txt")
        .with_status(500)
        .create();
    let c = server
        .mock("DELETE", "/me/drive/root:/c.txt")
        .with_status(204)
        .expect(0)
        .create();
    // 業務用も鍵を取りに GET する（#2750）。sharepointIds が無いので recycleBin は引かない。
    let _g = server
        .mock(
            "GET",
            Matcher::Regex(r"^/me/drive/root:/[abc]\.txt$".to_string()),
        )
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let paths = [od_path("a.txt"), od_path("b.txt"), od_path("c.txt")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    assert!(result.is_err());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    c.assert();
}

#[test]
fn personal_delete_returns_id_keys() {
    let mut server = Server::new();
    // 鍵には元の親の id も載る（親が未復元の子を、親のパスでなく id で見分けるため）。
    let _g = server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .expect(1)
        .create();
    let d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let trashed = fs
        .delete_items(&[od_path("a.txt")], None, None, None, None)
        .expect("delete");
    d.assert();
    assert_eq!(
        trashed,
        vec![crate::domain::file_system::TrashedItem {
            src: od_path("a.txt"),
            trash: PathBuf::from(KEY_A),
        }]
    );
}

/// 業務用で site を組めない（`sharepointIds` が無い）ときは recycleBin を引かず、削除は成功・
/// 材料なし（#2750）。落ちる条件: 鍵を組めないのに削除を失敗させる、または 3 欄の鍵を返して
/// `items/{id}/restore`（業務用は 400）で戻せるかのように記録する実装。
#[test]
fn business_delete_without_site_ids_has_no_material() {
    let mut server = Server::new();
    let g = server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .expect(1)
        .create();
    let d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let (outcome, result) = fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None);
    result.expect("delete");
    g.assert();
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// 元の場所に別の項目がいれば restore を呼ばない（呼ぶと既存の方が `a(1).txt` に改名される）。
#[test]
fn restore_conflict_other_item_does_not_call_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

#[test]
fn restore_same_id_already_live_is_ok_without_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("ID1"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("already restored");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

#[test]
fn restore_calls_restore_when_origin_missing() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

/// 元の親（ドライブのルート）が元の場所に居るのに 404 なら、ごみ箱からも消えている（gone）。
#[test]
fn restore_404_is_gone() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(404)
        .create();
    let _root = mock_root_live(&mut server);
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_A)]);
}

fn restore_with_origin(
    fs: &OneDriveFileSystem,
    src: &str,
    key: &str,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: PathBuf::from(src),
            trash: PathBuf::from(key),
        }],
        None,
        None,
        None,
    )
}

/// `items/{id}` 形式の元パス（viewid 経由で開いた項目）は消えた後に解決できないが、鍵に残した
/// 削除時の item_path で元の場所を確かめてから restore へ届く。`items/ID1` の解決は呼ばない。
/// 落ちる条件: 元パスの解決で止める実装（`Z` が毎回同じエラーで詰まる）。
#[test]
fn restore_with_item_id_origin_checks_via_key_path() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let resolve = server
        .mock("GET", "/me/drive/items/ID1")
        .with_status(404)
        .expect(0)
        .create();
    let g = mock_id_get(&mut server, "a.txt", None, 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_with_origin(&fs, "https://onedrive.live.com/items/ID1", KEY_A);
    result.expect("restore");
    resolve.assert();
    g.assert();
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

/// `items/{id}` 形式の元パスでも衝突確認を省かない（PR#2752 の P2）。元の場所に別の項目が
/// いれば restore を呼ばない。落ちる条件: この形の元パスで確認を飛ばす実装（既存が改名される）。
#[test]
fn restore_with_item_id_origin_still_detects_conflict() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_with_origin(&fs, "https://onedrive.live.com/items/ID1", KEY_A);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

const KEY_SUB_A: &str = "ID1|SUB|sub/a.txt";

/// 元の親 `SUB` の下の子 `sub/a.txt` を戻す。親の**旧パス**（`root:/sub`）に居る項目の id を
/// `at_parent_path`、元の親 `SUB` の生死を `parent_live` で決める。
///
/// restore はパス宛てで、元の親が動いた後は 404、旧パスに同名の別フォルダーが居ればその中へ
/// 200 で戻る（実測 2026-10-24、#2775）。だから restore を呼ぶのは旧パスに元の親が居るとき
/// だけで、ここでは 404（ごみ箱からも消えた）を返させる。それ以外は `items/SUB` で「まだ戻って
/// いない」と「動いた」を分け、どちらも restore を呼ばない（`expect(0)`）。
fn restore_child(
    at_parent_path: Option<&str>,
    parent_live: bool,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    restore_child_answering(at_parent_path, parent_live, 404)
}

/// [`restore_child`] の restore の応答を `restore_status` にしたもの（呼ばれるのは旧パスに元の
/// 親が居るときだけ）。
fn restore_child_answering(
    at_parent_path: Option<&str>,
    parent_live: bool,
    restore_status: usize,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    let mut server = Server::new();
    let in_place = at_parent_path == Some("SUB");
    let _g = mock_id_get(&mut server, "sub/a.txt", None, 1);
    let restore = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(restore_status)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(usize::from(in_place))
        .create();
    let by_path = mock_id_get(&mut server, "sub", at_parent_path, 1);
    let parent = server
        .mock("GET", "/me/drive/items/SUB")
        .match_query(Matcher::Any)
        .expect(usize::from(!in_place));
    let parent = if parent_live {
        parent
            .with_status(200)
            .with_body(r#"{"id":"SUB"}"#)
            .create()
    } else {
        parent
            .with_status(404)
            .with_body(r#"{"error":{"code":"itemNotFound"}}"#)
            .create()
    };
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let out = restore_with_origin(&fs, "https://onedrive.live.com/sub/a.txt", KEY_SUB_A);
    parent.assert();
    by_path.assert();
    restore.assert();
    out
}

/// restore を呼ばずに記録へ残したか（`gone` にも `restored` にも載らない）。残した理由のエラーを返す。
fn assert_kept(
    (outcome, result): (
        crate::domain::file_system::TrashRestoreOutcome,
        Result<(), AppError>,
    ),
) -> AppError {
    assert!(outcome.gone.is_empty() && outcome.restored.is_empty());
    let err = result.expect_err("must not restore");
    assert!(!matches!(err, AppError::PathNotFound(_)), "{err:?}");
    err
}

/// 元の親がまだ戻っていない子は、restore を呼ばずに記録へ残す（PR#2752 の P2）。落ちる条件:
/// restore を呼んで 404 を `PathNotFound`（gone）にする実装、または呼んでしまう実装。
#[test]
fn restore_404_with_parent_missing_is_not_gone() {
    assert_kept(restore_child(None, false));
}

/// 元の親の復元が同名の別フォルダーとの衝突で止まった回（親のパスには別フォルダー `OTHER` が
/// 居るが、元の親 `SUB` はまだごみ箱）でも、子を捨てず、別フォルダーの中へも戻さない（PR#2752 の
/// P2 の再指摘。実測では restore を呼ぶと子は別の `sub` の中へ 200 で戻った）。落ちる条件: 親の
/// **パス**に何かが在ることで「親は戻った」と読む実装、または restore を呼んでしまう実装。
#[test]
fn restore_404_with_same_named_other_parent_is_not_gone() {
    assert_kept(restore_child(Some("OTHER"), false));
}

/// 元の親が旧パスに居れば、子を restore で戻す（`items/SUB` は引かない）。落ちる条件: 旧パスとの
/// 照合を反転させるなど、親が元の場所に居る子まで止めてしまう実装（Z が一切効かない）。
#[test]
fn restore_with_parent_in_place_restores_child() {
    let (outcome, result) = restore_child_answering(Some("SUB"), true, 200);
    result.expect("restore");
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_SUB_A)]);
}

/// 元の親が生きていて旧パスに居るのに 404 なら、ごみ箱からも消えている（gone）。
#[test]
fn restore_404_with_parent_live_is_gone() {
    let (outcome, result) = restore_child(Some("SUB"), true);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_SUB_A)]);
}

/// 元の親が削除の後に移動・改名された（生きているが旧パスに居ない）なら、restore を呼ばずに記録へ
/// 残す（#2775）。restore はパス宛てで 404 になり、親を元へ戻せば 200 で戻る（実測）。落ちる条件:
/// 親の id の生死だけを見て restore を呼び、404 を gone にして記録を捨てる実装（Z が二度と効かない）。
#[test]
fn restore_with_parent_moved_keeps_record() {
    let err = assert_kept(restore_child(None, true));
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.contains("moved")),
        "{err:?}"
    );
}

/// 元の親が移動され、旧パスに同名の別フォルダー `OTHER` が居るなら、その中へ戻さない（#2775）。
/// 実測では restore は別フォルダーの中へ 200 で戻った。落ちる条件: 親の id の生死だけを見て
/// restore を呼ぶ実装。
#[test]
fn restore_with_other_folder_at_parent_path_keeps_record() {
    let err = assert_kept(restore_child(Some("OTHER"), true));
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.contains("moved")),
        "{err:?}"
    );
}

#[test]
fn supports_trash_restore_for_personal_and_business() {
    let url = "http://localhost";
    assert!(create_test_fs(url, OneDriveType::Personal).supports_trash_restore());
    assert!(create_test_fs(url, OneDriveType::Business).supports_trash_restore());
}

// ─── 業務用 OneDrive の recycleBin（beta）での Z（#2750）─────────────────────

const BIN_LIST_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items";
const BIN_RESTORE_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items/restore";
/// 業務用の削除が返す鍵（`{id}|{親 id}|{item_path}|{site}|{recycleBin id}`）。
const KEY_BIN: &str = "ID1|ROOT|a.txt|host.sharepoint.com,SID,WID|R1";
const ITEM_LOCATION: &str = "personal/u/Documents";

fn bin_list(entries: &[(&str, &str)]) -> String {
    let values: Vec<String> = entries
        .iter()
        .map(|(id, loc)| format!(r#"{{"id":"{id}","deletedFromLocation":"{loc}"}}"#))
        .collect();
    format!(r#"{{"value":[{}]}}"#, values.join(","))
}

/// recycleBin の一覧を、n 回目（0 始まり）の要求には `body(n)` で答える mock と、要求回数の
/// カウンタ。前後の一覧を 1 本の mock で区別するために回数で出し分ける。
fn mock_bin_list_by_call(
    server: &mut Server,
    body: impl Fn(usize) -> String + Send + Sync + 'static,
) -> (mockito::Mock, Arc<std::sync::atomic::AtomicUsize>) {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let m = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body_from_request(move |_| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            body(n).into_bytes()
        })
        .create();
    (m, calls)
}

/// 削除前の GET（`sharepointIds` と `webUrl` つき）。
fn mock_business_item_get(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(
            r#"{"id":"ID1","name":"a.txt","parentReference":{"id":"ROOT"},
"sharepointIds":{"siteUrl":"https://host.sharepoint.com/personal/u","siteId":"SID","webId":"WID"},
"webUrl":"https://host.sharepoint.com/personal/u/Documents/a.txt"}"#,
        )
        .create()
}

/// 元の親の場所を組む drive の webUrl（`status` が 200 以外なら取得失敗）。a.txt はルート直下
/// なので場所は `personal/u/Documents`（[`ITEM_LOCATION`]）。
fn mock_business_drive(server: &mut Server, status: usize) -> mockito::Mock {
    server
        .mock("GET", "/me/drive")
        .match_query(Matcher::Any)
        .with_status(status)
        .with_body(r#"{"webUrl":"https://host.sharepoint.com/personal/u/Documents"}"#)
        .create()
}

fn mock_business_delete(server: &mut Server) -> mockito::Mock {
    server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create()
}

fn delete_a(
    server: &Server,
) -> (
    crate::domain::file_system::DeleteOutcome,
    Result<(), AppError>,
) {
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None)
}

/// 削除の前後の一覧の差が recycleBin の id になる。落ちる条件: 前後の差を取らず後の一覧の
/// 先頭（削除前からある X）を拾う実装、鍵の欄順・site の組み方が違う実装。
#[test]
fn business_delete_records_recycle_bin_key() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[("X", ITEM_LOCATION)])
        } else {
            bin_list(&[("X", ITEM_LOCATION), ("R1", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert_eq!(outcome.trashed.len(), 1);
    assert_eq!(outcome.trashed[0].trash, PathBuf::from(KEY_BIN));
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// 後の一覧に新しい行が無ければ材料なし（前 1 回 + 後 4 回の計 5 回引く）。落ちる条件:
/// 新しい行が無いのに鍵を作る実装、引き直しをしない実装（実測では載るまで遅れうる）。
#[test]
fn business_delete_without_new_bin_entry_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |_| bin_list(&[("X", ITEM_LOCATION)]));
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
}

/// 新しい行が 2 件なら、webUrl から組んだ元の親の場所と `deletedFromLocation` が一致する方を
/// 取る。落ちる条件: 先頭を取る実装、絞り込まず材料なしにする実装。
#[test]
fn business_delete_two_new_entries_narrow_by_location() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R0", "personal/u/Other"), ("R1", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert_eq!(outcome.trashed.len(), 1);
    assert_eq!(outcome.trashed[0].trash, PathBuf::from(KEY_BIN));
}

/// 新しい 2 件が同じ場所なら 1 件に定まらないので材料なし（削除は成功）。落ちる条件: 曖昧なのに
/// どちらかを選ぶ実装（別の項目を戻してしまう）。
#[test]
fn business_delete_two_new_entries_same_location_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R1", ITEM_LOCATION), ("R2", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// 前の一覧が失敗しても削除は行い、成功・材料なし。落ちる条件: beta の失敗で削除を止める、
/// または失敗を握りつぶして鍵を作る実装。
#[test]
fn business_delete_bin_list_failure_still_deletes() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let list = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(500)
        .with_body(r#"{"error":{"code":"generalException"}}"#)
        .expect(1)
        .create();
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    list.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// 一覧の nextLink を辿る。1 ページ目は空で 2 ページ目に X があり、削除後も同じ。落ちる条件:
/// ページを辿らない実装（前に X を控えそこね、後の一覧で X を新しい行と取り違える）。
#[test]
fn business_delete_follows_bin_next_link() {
    let mut server = Server::new();
    let next = format!("{}{BIN_LIST_PATH}?page=2", server.url());
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, move |n| {
        if n % 2 == 0 {
            format!(r#"{{"value":[],"@odata.nextLink":"{next}"}}"#)
        } else {
            bin_list(&[("X", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// 新しい行が 1 件でも場所が違えば採らない（共有サイトで他人の同名を鍵にしない）。引き直しても
/// 現れないので材料なし・一覧は計 5 回。落ちる条件: 場所を見ずに 1 件を採る旧実装。
#[test]
fn business_delete_single_new_entry_at_other_location_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R9", "personal/u/Other")])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
}

/// drive の webUrl を取れなければ場所を組めず、材料なし（削除は成功・DELETE は 1 回）。落ちる
/// 条件: 場所なしで差分だけから鍵を作る実装、drive の失敗で削除を止める実装。
#[test]
fn business_delete_drive_web_url_failure_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 500);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |_| bin_list(&[("R1", ITEM_LOCATION)]));
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// 在否確認は nextLink を辿る。1 ページ目が空で 2 ページ目に R1 があっても在る扱いで restore へ
/// 進む。落ちる条件: 1 ページ目しか見ず、在る項目を「無い」（gone）と読む実装。
#[test]
fn business_restore_finds_bin_item_on_second_page() {
    let mut server = Server::new();
    let next = format!("{}{BIN_LIST_PATH}?page=2", server.url());
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, move |n| {
        if n == 0 {
            format!(r#"{{"value":[],"@odata.nextLink":"{next}"}}"#)
        } else {
            bin_list(&[("R1", ITEM_LOCATION)])
        }
    });
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 1);
    let (outcome, result) = restore_bin(&server);
    result.expect("restore");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.gone.is_empty());
}

/// bin の項目が `bin_has` のとき（`None` なら空）の一覧 mock。
fn mock_bin_filter(server: &mut Server, bin_has: Option<&str>) -> mockito::Mock {
    let body = match bin_has {
        Some(id) => bin_list(&[(id, ITEM_LOCATION)]),
        None => bin_list(&[]),
    };
    server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(body)
        .expect(1)
        .create()
}

fn mock_bin_restore(
    server: &mut Server,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", BIN_RESTORE_PATH)
        .match_body(Matcher::Json(serde_json::json!({"ids": ["R1"]})))
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

fn restore_bin(
    server: &Server,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    restore_with_origin(&fs, "https://onedrive.live.com/a.txt", KEY_BIN)
}

/// 元の場所が空き、bin に居て、親も元の場所なら beta の restore を bin の id で 1 回呼ぶ。落ちる
/// 条件: `items/{id}/restore`（業務用は 400）を呼ぶ実装、driveItem の id を送る実装。
#[test]
fn business_restore_posts_beta_restore_with_bin_id() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 1);
    let (outcome, result) = restore_bin(&server);
    result.expect("restore");
    has.assert();
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.gone.is_empty());
}

/// 元の場所に別の項目がいれば restore を呼ばない。落ちる条件: 衝突確認を省く実装（既存が
/// 改名される）。
#[test]
fn business_restore_conflict_does_not_call_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let (outcome, result) = restore_bin(&server);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// bin の filter が空ならごみ箱から消えている（gone）。restore は呼ばない（無い id は要求全体の
/// 400 になる）。落ちる条件: 確認せず restore を呼ぶ実装、空を gone でなくエラーにする実装。
#[test]
fn business_restore_absent_from_bin_is_gone() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let has = mock_bin_filter(&mut server, None);
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let (outcome, result) = restore_bin(&server);
    has.assert();
    r.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.restored.is_empty());
}

/// 親のパスに別の項目が居れば restore を呼ばず記録に残す（restore は削除時のパス宛て）。落ちる
/// 条件: 親の照合を省く実装（別フォルダーの中へ戻る）、gone にして記録を捨てる実装。
#[test]
fn business_restore_parent_moved_keeps_record() {
    let mut server = Server::new();
    let _root = server
        .mock("GET", "/me/drive/root")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"OTHER"}"#)
        .create();
    let _parent = server
        .mock("GET", "/me/drive/items/ROOT")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ROOT"}"#)
        .create();
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let err = assert_kept(restore_bin(&server));
    r.assert();
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.contains("moved")),
        "{err:?}"
    );
}

/// 207 の `value[0].error` は項目別の失敗で、エラーにする（gone にも restored にもしない）。落ちる
/// 条件: 207 を成功と読む実装（戻っていないのに記録が消える）、gone に倒す実装。
#[test]
fn business_restore_item_error_in_207_is_error_not_gone() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(
        &mut server,
        207,
        r#"{"value":[{"error":{"message":"Unsupported extension property type from backend."}}]}"#,
        1,
    );
    let err = assert_kept(restore_bin(&server));
    r.assert();
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.contains("Unsupported extension")),
        "{err:?}"
    );
}

/// 400 はエラー（gone でも成功でもない）。落ちる条件: 400 を成功・gone に読む実装。
#[test]
fn business_restore_400_is_error() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(
        &mut server,
        400,
        r#"{"error":{"code":"badArgument","message":"bad"}}"#,
        1,
    );
    assert_kept(restore_bin(&server));
    r.assert();
}

/// 個人用の restore は beta でなく `items/{id}/restore` のまま（#2750 の経路は業務用だけ）。落ちる
/// 条件: 個人用まで recycleBin の経路へ振る実装。
#[test]
fn personal_restore_still_uses_items_restore() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let beta = server
        .mock("POST", BIN_RESTORE_PATH)
        .with_status(207)
        .expect(0)
        .create();
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    r.assert();
    beta.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}
