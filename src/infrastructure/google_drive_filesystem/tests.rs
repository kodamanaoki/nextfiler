use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileSystem, FileType, ItemSubkind, SearchableFileSystem, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::google_export::{GoogleExportFormats, GoogleNativeKind};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider};
use crate::infrastructure::rest_cloud_test_support::{
    self, EndpointFixture, ListPageFixture, PaginationFixture, RestCloudProviderCase,
};
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use provider::{GoogleDriveProvider, extract_file_id};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ─── 共通ヘルパー ─────────────────────────────────────────────────────────────

/// provider レベルテスト用の HTTP クライアント。
fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// provider レベルテスト用の `CloudHttp` を借用で組み立てるためのマクロ。
/// `token` はダミー（`AuthService` を要さず、モックサーバーはトークンを検証しない）。
macro_rules! http {
    ($client:expr, $url:expr) => {
        CloudHttp {
            client: &$client,
            base_url: &$url,
            token: "dummy_token",
        }
    };
}

/// FS レベルテスト（`resolve_existing` / `resolve_virtual_path` / 件数ループ / 衝突解決）
/// 用に、モックサーバー URL を注入した [`GoogleDriveFileSystem`] を作る。
fn create_test_fs(url: &str) -> GoogleDriveFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::GoogleDrive);
    GoogleDriveFileSystem::new(auth_service).with_base_url(url)
}

// ─── 共通契約（Box と同型）─────────────────────────────────────────────────────

/// Google Drive を [`rest_cloud_test_support`] の契約ハーネスに掛けるためのケース記述。
///
/// 検証はハーネス側にあり、ここには Google Drive の URL と JSON の綴りだけを置く
/// （size が JSON 文字列で返る点も、この本文がそのまま deserializer の検証になる）。
fn contract_case() -> RestCloudProviderCase {
    RestCloudProviderCase {
        label: "Google Drive",
        service_type: ServiceType::GoogleDrive,
        path_scheme: "gdrive://",
        extract_file_id,
        root_id: "root",
        write_parent_id: "PARENT_ID",
        list: ListPageFixture {
            // `createdTime`（#1748）と `shortcutDetails`（#1869）を要求していることまで
            // URL で縛る。**一覧で要求していないと、フォルダーへのショートカットを
            // フォルダーとして並べる材料がそもそも届かない**——応答の側だけを見ていると、
            // モックが勝手に載せてくれるので気付けない。
            url_pattern: r"^/files\?q=.*createdTime.*shortcutDetails",
            body: r#"{"files":[
                {"id":"11","name":"docs","mimeType":"application/vnd.google-apps.folder"},
                {"id":"22","name":"memo.txt","mimeType":"text/plain","size":"42","modifiedTime":"2024-01-02T03:04:05Z","createdTime":"2023-11-05T09:02:03Z"}
            ]}"#,
            file_modified_epoch: 1_704_164_645,
            // 更新日時とは別の時刻にしてある（同値だと取り違えが緑になる）。
            file_created_epoch: 1_699_174_923,
        },
        pagination: PaginationFixture {
            // 1 ページ目は pageToken 無しの初回リクエスト。URL は `orderBy=folder,name` で
            // 終わる（継続リクエストは末尾に `&pageToken=...` が付くため末尾アンカーで
            // 相互排他になる）。nextPageToken を返して 2 ページ目へ続かせる。
            page1_pattern: r"orderBy=folder,name$",
            page1_body: r#"{"nextPageToken":"P2","files":[{"id":"1","name":"a","mimeType":"text/plain"}]}"#,
            page2_pattern: r"pageToken=P2",
            page2_body: r#"{"files":[{"id":"2","name":"b","mimeType":"text/plain"}]}"#,
        },
        create_file: EndpointFixture {
            path: "/files",
            status: 200,
            body: r#"{"id":"77","name":"a.txt","mimeType":"text/plain"}"#,
        },
        copy_one: EndpointFixture {
            path: "/files/10/copy",
            status: 200,
            body: r#"{"id":"100","name":"copy.txt","mimeType":"text/plain"}"#,
        },
    }
}

#[test]
fn google_drive_satisfies_the_rest_cloud_provider_contract() {
    rest_cloud_test_support::assert_contract::<GoogleDriveProvider>(&contract_case());
}

#[tokio::test]
async fn google_drive_satisfies_the_rest_cloud_provider_api_contract() {
    rest_cloud_test_support::assert_api_contract::<GoogleDriveProvider>(&contract_case()).await;
}

// ─── 読み取り（provider レベル）─────────────────────────────────────────────────

/// まだ続きがある場合、`list_page` は `nextPageToken` を継続カーソルとして返す。
///
/// カーソルには**そのページを取った親 id** が綴じ込まれる（#1869）。ショートカットの下を
/// 列挙しているとき、2 ページ目の `q` を参照先の id で組み直すために要る。共通層は
/// この値を素通しするだけなので、綴りは `list_page` の中だけで閉じている。
#[tokio::test]
async fn test_list_page_returns_next_page_token() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=".to_string()))
        .with_status(200)
        .with_body(
            r#"{"nextPageToken":"TOKEN2","files":[{"id":"1","name":"a","mimeType":"text/plain"}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a");
    assert_eq!(next, Some("root\u{1}TOKEN2".to_string()));
}

/// 403 + reason=ACCESS_TOKEN_SCOPE_INSUFFICIENT は生 JSON ではなく
/// 再ログインを促す `AuthorizationScopeInsufficient` に落とす（#665）。
#[tokio::test]
async fn test_list_page_scope_insufficient_maps_to_reauth_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=".to_string()))
        .with_status(403)
        .with_body(
            r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED","errors":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect_err("scope insufficient should error");

    match err {
        AppError::AuthorizationScopeInsufficient(service) => assert_eq!(service, "Google Drive"),
        other => panic!("expected AuthorizationScopeInsufficient, got {other:?}"),
    }
}

/// スコープ不足以外の 403 は従来どおり `GoogleDriveError`（生本文込み）のままにする。
#[tokio::test]
async fn test_list_page_other_403_stays_google_drive_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=".to_string()))
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"message":"The user does not have sufficient permissions for file X.","status":"PERMISSION_DENIED","errors":[{"reason":"insufficientFilePermissions"}]}}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect_err("403 should error");

    match err {
        AppError::GoogleDriveError(msg) => {
            assert!(msg.contains("list_children"), "context preserved: {msg}");
            assert!(msg.contains("403"), "status preserved: {msg}");
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// `get_metadata` は単一 `/files/{id}` を引く（Box のような folder↔file フォールバック不要）。
/// コピー元として渡る `gdrive://{id}` を裸 id に正規化して API を叩く（#462）。
#[tokio::test]
async fn test_get_metadata_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // 裸 id `/files/ABC` のみにマッチ。剥がし損ねると `/files/gdrive://ABC` でマッチせず失敗する。
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"foo.txt","mimeType":"text/plain"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("gdrive://ABC"))
        .await
        .expect("get_metadata should normalize gdrive:// to bare id");

    assert_eq!(item.name, "foo.txt");
    assert_eq!(item.file_type, FileType::File);
    m.assert_async().await;
}

/// 消えた項目の 404 は [`AppError::PathNotFound`] へ落とす（#1310）。
///
/// 表示中フォルダーの自己削除判定は「確かに無い」と「判定不能」の区別だけを頼りに、畳んで祖先へ
/// 飛ぶという後戻りできない動作を決める。生の `GoogleDriveError` のままだと判定不能に倒れて
/// フォールバックが起きない。Graph / Dropbox / Box / WebDAV / SFTP / FTP は既に同じ形で返す。
#[tokio::test]
async fn test_get_metadata_maps_404_to_path_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/GONE".to_string()))
        .with_status(404)
        .with_body(
            r#"{"error":{"code":404,"message":"File not found: GONE.","status":"NOT_FOUND"}}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .get_metadata(&http!(client, url), Path::new("gdrive://GONE"))
        .await
        .expect_err("404 should error");

    match err {
        AppError::PathNotFound(p) => assert!(p.contains("GONE"), "対象が分かること: {p}"),
        other => panic!("expected PathNotFound, got {other:?}"),
    }
}

/// 対照: 404 **以外**の失敗は従来どおり `GoogleDriveError`（生本文込み）のまま。ここまで
/// `PathNotFound` に畳むと、サーバー障害や権限不足で表示中フォルダーから飛ばされる。
#[tokio::test]
async fn test_get_metadata_keeps_other_failures_as_google_drive_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"code":500,"message":"Internal Error"}}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .get_metadata(&http!(client, url), Path::new("gdrive://ABC"))
        .await
        .expect_err("500 should error");

    match err {
        AppError::GoogleDriveError(msg) => {
            assert!(msg.contains("get_drive_file"), "context preserved: {msg}");
            assert!(msg.contains("500"), "status preserved: {msg}");
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// ごみ箱内の項目（200 + `trashed: true`）は [`AppError::PathNotFound`] へ落とす（#2165）。
///
/// 一覧は `trashed = false` で絞るのに `files/{id}` は見ないので、そのままだとタグ掃除も表示中
/// フォルダーの消滅判定も「在る」と読む。Box はごみ箱内が 404 で「無い」なので、そこへ揃える。
///
/// モックは `fields` に `trashed` を含む要求にしかマッチしない——要求しなければ応答に載らず、
/// 判定の材料そのものが無い。
#[tokio::test]
async fn test_get_metadata_maps_trashed_to_path_not_found() {
    let mut server = Server::new_async().await;
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/TRASHED\?fields=.*trashed".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"id":"TRASHED","name":"old.txt","mimeType":"text/plain","trashed":true}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .get_metadata(&http!(client, url), Path::new("gdrive://TRASHED"))
        .await
        .expect_err("trashed item should be reported as missing");

    match err {
        AppError::PathNotFound(p) => assert!(p.contains("TRASHED"), "対象が分かること: {p}"),
        other => panic!("expected PathNotFound, got {other:?}"),
    }
    m.assert_async().await;
}

/// 対照: `trashed: false` は従来どおり項目を返す。`trashed` 欠落（要求しなかった応答）は
/// `test_get_metadata_strips_gdrive_scheme` が同じ `Ok` を固定している。
#[tokio::test]
async fn test_get_metadata_keeps_untrashed_item() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/LIVE".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"LIVE","name":"live.txt","mimeType":"text/plain","trashed":false}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("gdrive://LIVE"))
        .await
        .expect("untrashed item should be returned");
    assert_eq!(item.name, "live.txt");
}

/// FS レベル: `try_exists` はごみ箱内を `Ok(false)`、生きている項目を `Ok(true)` にする
/// （#2165）。`get_metadata` の `PathNotFound` が `exists_from_lookup`（#2139）まで届くことを
/// 固定する——タグ掃除が見るのはこの値。
#[test]
fn try_exists_is_false_for_a_trashed_item_and_true_otherwise() {
    let mut server = Server::new();
    let _trashed = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/TRASHED\?fields=.*trashed".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"id":"TRASHED","name":"old.txt","mimeType":"text/plain","trashed":true}"#)
        .create();
    let _live = server
        .mock("GET", Matcher::Regex(r"^/files/LIVE\?fields=".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"LIVE","name":"live.txt","mimeType":"text/plain","trashed":false}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(!fs.try_exists(Path::new("TRASHED")).unwrap());
    assert!(fs.try_exists(Path::new("LIVE")).unwrap());
}

/// `open_read` は `gdrive://{id}` を裸 id に正規化して `/files/{id}?alt=media` をダウンロードする
/// （#462, GD→ローカルコピー）。
#[test]
fn test_open_read_strips_gdrive_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?alt=media".to_string()))
        .with_status(200)
        .with_body("hello drive")
        .create();
    // **成功経路には 1 往復も足さない**（#1868 / PR#1876 レビュー P2）。名前を引くのは
    // ネイティブ形式に当たって落ちたときだけで、普通のファイルのコピー・D&D・ハッシュは
    // 従来どおり 1 往復で済む。
    let name_probe = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?fields=".to_string()))
        .expect(0)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("gdrive://ABC"))
        .expect("open_read should normalize gdrive:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello drive");
    m.assert();
    name_probe.assert();
}

/// ネイティブ形式（Google ドキュメント等）の `open_read` は `GoogleDriveNotDownloadable`（#1868）。
///
/// 本文は実測（2026-08-26、`application/vnd.google-apps.document` に `?alt=media`）をそのまま
/// 写したもの。**フォルダーに投げても同じ本文が返る**ので、この 1 本が両方を覆う。
///
/// **種別を確かめる往復は #1868 では足していない。** Box は引っ掛かる signal が無く
/// `/web_links/{id}` を撃つ必要があった（#1864）が、Drive は応答本文が理由を名乗る。
///
/// ここで `?fields=` が 1 本飛ぶのは **#1869 のショートカット探索**で、#1868 とは別の理由
/// （失敗したら参照先で引き直す）。ネイティブ形式は `shortcutDetails` を持たないので
/// 参照先は `None` になり、**最初の 403 の診断がそのまま残る**。
///
/// **その 1 本に名前を相乗りさせる**（PR#1876 レビュー P2）。`SHORTCUT_FIELDS` は元から
/// `name` を含むので、名前のために往復は増えない——`gd_shortcut_probe` の `expect(1)` が
/// それを固定する（名前用に 2 本目を撃つ実装にすると期待数を超えて落ちる）。
#[test]
fn test_open_read_native_google_doc_is_not_downloadable() {
    let mut server = Server::new();
    let download = server
        .mock("GET", Matcher::Regex(r"^/files/DOC\?alt=media".to_string()))
        .with_status(403)
        .with_body(
            r#"{"error":{"code":403,"message":"Only files with binary content can be downloaded. Use Export with Docs Editors files.","errors":[{"message":"Only files with binary content can be downloaded. Use Export with Docs Editors files.","domain":"global","reason":"fileNotDownloadable","location":"alt","locationType":"parameter"}]}}"#,
        )
        .create();
    // #1869 の探索。ショートカットではないので参照先は `None` になり、`name` だけが効く。
    let probe = gd_shortcut_probe(
        &mut server,
        "DOC",
        r#"{"id":"DOC","name":"EU5 doc","mimeType":"application/vnd.google-apps.document"}"#,
    );

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("gdrive://DOC"))
        .err()
        .expect("ネイティブ形式は読めないので Err になるはず");

    match err {
        AppError::GoogleDriveNotDownloadable(name) => assert_eq!(
            name.as_deref(),
            Some("EU5 doc"),
            "どれを書き出せばいいか分かるよう名前を運ぶこと"
        ),
        other => panic!("expected GoogleDriveNotDownloadable, got {other:?}"),
    }
    download.assert();
    probe.assert();
}

/// **名前を引けなくても種別の判定は変わらない**（PR#1876 レビュー P2）。
///
/// 名前は「あると助かる」ものであって、拒否の理由そのものではない。探索が落ちたときに元の
/// エラーを別物へすり替えると、直前の 403 が言っている内容を捨てることになる。`None` のまま
/// 名前に触れない文言（`error-google-drive-not-downloadable`）で出す——**id を代わりに
/// 埋めない**のは、`1a2B3c…` が利用者にとって雑音でしかないから（#1427）。
#[test]
fn test_open_read_native_google_doc_without_a_resolvable_name() {
    let mut server = Server::new();
    let _download = server
        .mock("GET", Matcher::Regex(r"^/files/DOC\?alt=media".to_string()))
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .create();
    // 探索そのものが失敗する（通信断・認証切れ・404 の代表）。
    let probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/DOC\?fields=.*shortcutDetails".to_string()),
        )
        .with_status(500)
        .with_body("boom")
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("gdrive://DOC"))
        .err()
        .expect("ネイティブ形式は読めないので Err になるはず");

    assert!(
        matches!(err, AppError::GoogleDriveNotDownloadable(None)),
        "名前が引けなくても GoogleDriveNotDownloadable のままであること: {err:?}"
    );
    probe.assert();
}

/// **スコープ不足の 403 は従来どおり再ログインを促す**（#1868）。
///
/// 本件の直しは同じ 403 にもう 1 本の規則を足すものなので、先に在った分岐を食わないことを
/// 固定する。ここが逆転すると、本当に権限が足りていないときに「ブラウザーで書き出せ」と
/// 案内することになり、#1868 と逆向きの誤誘導になる。
#[test]
fn test_open_read_scope_insufficient_still_asks_for_relogin() {
    let mut server = Server::new();
    // #1869 の探索は失敗の種類を問わず飛ぶ。ショートカットでなければ**最初の失敗**が
    // そのまま返るので、スコープ不足の診断が「参照先を引けなかった」に化けない。
    let probe = gd_shortcut_probe(
        &mut server,
        "ABC",
        r#"{"id":"ABC","name":"a.txt","mimeType":"text/plain"}"#,
    );
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?alt=media".to_string()))
        .with_status(403)
        .with_body(
            r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED","errors":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#,
        )
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("gdrive://ABC"))
        .err()
        .expect("scope insufficient should error");

    match err {
        AppError::AuthorizationScopeInsufficient(service) => assert_eq!(service, "Google Drive"),
        other => panic!("expected AuthorizationScopeInsufficient, got {other:?}"),
    }
    probe.assert();
}

/// **`fileNotDownloadable` を含んでいても 403 でなければ落とさない**（#1868）。
///
/// 判定は「その綴りが在るか」と「403 か」の 2 つで、`contains` だけを見る形に緩めると
/// この test は同じ答えを返してしまう。Drive がこの理由を返すのは実測でも 403 のときだけ
/// （`?alt=media` / `export`）なので、状態も規則の一部だと明示しておく。
#[test]
fn test_open_read_not_downloadable_wording_outside_403_stays_raw() {
    let mut server = Server::new();
    let probe = gd_shortcut_probe(
        &mut server,
        "ABC",
        r#"{"id":"ABC","name":"a.txt","mimeType":"text/plain"}"#,
    );
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?alt=media".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"code":500,"message":"backend error","errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("gdrive://ABC"))
        .err()
        .expect("500 should error");

    match err {
        AppError::GoogleDriveError(msg) => assert!(msg.contains("500"), "status preserved: {msg}"),
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
    probe.assert();
}

/// 単一セグメントの Google Drive パスに対し、**ルートまで**祖先を辿ってチェーンにする
/// （#1778。複数親モデルの先頭親を採用）。
#[test]
fn test_resolve_virtual_path_fills_parent_chain() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/11".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"11","name":"docs","mimeType":"application/vnd.google-apps.folder","parents":["root"]}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(segments.len(), 2);
            // 親はルート(root) なので表示名は "Google Drive" に正規化される
            assert_eq!(
                segments[0],
                ("root".to_string(), "Google Drive".to_string())
            );
            assert_eq!(segments[1], ("11".to_string(), "docs".to_string()));
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

/// 祖先が何段あってもルートまで辿る（#1778）。段ごとに `files.get` が 1 回ずつ要る。
///
/// **`parents` が返すのは直親の id だけ**なので、名前は 1 段ごとに引き直すしかない
/// （`path_collection` が全段返る Box とはここが違う）。1 段で止めていた頃は、深いところに
/// 置いたファイルの「場所」が親フォルダー 1 つぶんしか出せなかった。
#[test]
fn test_resolve_virtual_path_walks_every_hop_to_the_root() {
    let mut server = Server::new();
    let leaf = server
        .mock("GET", Matcher::Regex(r"^/files/leaf".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"leaf","name":"報告書.docx","mimeType":"text/plain","parents":["q1"]}"#)
        .expect(1)
        .create();
    let q1 = server
        .mock("GET", Matcher::Regex(r"^/files/q1".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"q1","name":"Q1","mimeType":"application/vnd.google-apps.folder","parents":["work"]}"#,
        )
        .expect(1)
        .create();
    let work = server
        .mock("GET", Matcher::Regex(r"^/files/work".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"work","name":"work","mimeType":"application/vnd.google-apps.folder","parents":["root"]}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("leaf".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(
                segments,
                vec![
                    ("root".to_string(), "Google Drive".to_string()),
                    ("work".to_string(), "work".to_string()),
                    ("q1".to_string(), "Q1".to_string()),
                    ("leaf".to_string(), "報告書.docx".to_string()),
                ]
            );
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
    leaf.assert();
    q1.assert();
    work.assert();
}

/// 祖先は**1 回しか引かない**——同じフォルダーに入った 2 件を続けて補完しても、共有する
/// 祖先の `files.get` は 1 回で済む（#1778）。
///
/// タグの横断集約は 1 件ごとに補完を要求するので、ここが効かないと往復は件数×深さになる。
/// **起点の項目自身は覚えない**ことも対で見る（覚えるとファイルの改名を引きずるだけ）。
#[test]
fn test_resolve_virtual_path_shares_ancestors_between_items() {
    let mut server = Server::new();
    let first = server
        .mock("GET", Matcher::Regex(r"^/files/a1".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"a1","name":"a.txt","mimeType":"text/plain","parents":["work"]}"#)
        .expect(1)
        .create();
    let second = server
        .mock("GET", Matcher::Regex(r"^/files/b2".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"b2","name":"b.txt","mimeType":"text/plain","parents":["work"]}"#)
        .expect(1)
        .create();
    let shared = server
        .mock("GET", Matcher::Regex(r"^/files/work".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"work","name":"work","mimeType":"application/vnd.google-apps.folder","parents":["root"]}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    for id in ["a1", "b2"] {
        let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
            segments: vec![(id.to_string(), String::new())],
        });
        match resolved {
            VirtualPath::GoogleDrive { segments } => {
                assert_eq!(segments.len(), 3, "{id} のチェーンはルートまで揃う");
                assert_eq!(segments[1], ("work".to_string(), "work".to_string()));
            }
            other => panic!("expected GoogleDrive variant, got {other:?}"),
        }
    }
    first.assert();
    second.assert();
    // 2 件が共有する祖先は覚え書きから返る。
    shared.assert();
}

/// 途中の `files.get` が失敗したら**入力のまま**返す（#1778）。
///
/// そこまでのチェーンを返すと「途中から始まる絶対所在」になる。しかもそれは自己整合するので、
/// 受け取り側の照合（`item_location_of` がアドレス欄と突き合わせる）でも気付けない——
/// 上の階層が消えた場所が、正しい所在として画面に出てしまう。
#[test]
fn test_resolve_virtual_path_keeps_input_when_a_hop_fails() {
    let mut server = Server::new();
    let _leaf = server
        .mock("GET", Matcher::Regex(r"^/files/leaf".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"leaf","name":"a.txt","mimeType":"text/plain","parents":["gone"]}"#)
        .create();
    let _gone = server
        .mock("GET", Matcher::Regex(r"^/files/gone".to_string()))
        .with_status(500)
        .with_body("boom")
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("leaf".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(segments, vec![("leaf".to_string(), String::new())]);
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

/// 親が自分を指す応答でも止まる（#1778）。上限に当たったチェーンは閉じていないので使わない。
#[test]
fn test_resolve_virtual_path_stops_on_a_cyclic_parent() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/loop".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"loop","name":"loop","mimeType":"application/vnd.google-apps.folder","parents":["loop"]}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("loop".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(segments, vec![("loop".to_string(), String::new())]);
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

/// `parents` が返す**ルートの実 id** は `("root", "Google Drive")` へ揃える（#1778）。
///
/// Drive が返すのは `root` エイリアスではなく実 id なので、そのまま載せると頭が
/// `(0AJ…, "マイドライブ")` になる。ツリーから降りて着いた同じ場所の頭は
/// `("root", "Google Drive")` なので、**同じ場所の綴りが 2 通り**になってアドレス欄・
/// パンくず・「場所」列が経路で食い違う（#1779 と同型）。
#[test]
fn test_resolve_virtual_path_normalizes_the_real_root_id() {
    let mut server = Server::new();
    let _leaf = server
        .mock("GET", Matcher::Regex(r"^/files/leaf".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"leaf","name":"a.txt","mimeType":"text/plain","parents":["0AJreal"]}"#)
        .create();
    let _root_folder = server
        .mock("GET", Matcher::Regex(r"^/files/0AJreal".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"0AJreal","name":"マイドライブ","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create();
    // `fileId=root` はエイリアス。ここで実 id が分かる（アカウントごとに不変）。
    let _root_alias = server
        .mock("GET", Matcher::Regex(r"^/files/root".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"0AJreal","name":"マイドライブ","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("leaf".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(
                segments,
                vec![
                    ("root".to_string(), "Google Drive".to_string()),
                    ("leaf".to_string(), "a.txt".to_string()),
                ]
            );
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

/// 親を 1 つも持たない項目（「共有アイテム」に置かれたもの）は、自分 1 段が**完全なチェーン**
/// なのでそのまま返す（#1778）。所在が出ないのは正しい。
///
/// **ルートの実 id と照らして違うことを確かめてから**そのまま返す——「親が無い」だけで
/// ルート扱いにすると、共有された項目がアカウントのルート直下に置かれているように見える。
#[test]
fn test_resolve_virtual_path_accepts_a_parentless_item() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/orphan".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"orphan","name":"共有された.txt","mimeType":"text/plain"}"#)
        .create();
    let _root_alias = server
        .mock("GET", Matcher::Regex(r"^/files/root".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"0AJreal","name":"マイドライブ","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::GoogleDrive {
        segments: vec![("orphan".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::GoogleDrive { segments } => {
            assert_eq!(
                segments,
                vec![("orphan".to_string(), "共有された.txt".to_string())]
            );
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

// ─── 書き込み（provider レベル）─────────────────────────────────────────────────

/// `create_dir` は `POST /files` で作成し、新しい実 id を返す（入れ子コピーの親伝播に必須）。
#[tokio::test]
async fn test_create_dir_returns_real_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(
            r#"{"id":"NEW_DIR_ID","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    // 親 id 直下に "sub" を作成する。親と名前は分かれたまま渡る（#1855）。
    let created = provider
        .create_dir(&http!(client, url), Path::new("PARENT_ID"), "sub")
        .await
        .expect("create_dir should succeed");

    assert_eq!(created, PathBuf::from("NEW_DIR_ID"));
}

/// **区切りを含む名前でも親 id が壊れない**（#1855）。
///
/// Drive は項目名に `/` と `\` を許す。以前は `create_dir` が「親と名前を連結した 1 本のパス」
/// を受けて `Path::file_name()` / `Path::parent()` で割り戻していたので、`a/b` は名前が `b`・
/// 親が `PARENT_ID/a`（実在しない id）になり `POST /files` が 404 で落ちていた。Windows の
/// `Path` は `\` も区切りとして扱うため、**円記号でも同じ割れ方**をする。
///
/// 測るのは綴りではなく**要求の中身**——`name` が打たれたとおりで、`parents` が親 id そのもの
/// であること。ここが割り戻しへ戻ると `name` も `parents` も同時に変わるので、本文を完全一致で
/// 見れば必ず落ちる。
#[tokio::test]
async fn create_dir_keeps_the_parent_id_for_names_containing_separators() {
    for name in ["a/b", "a\\b", "2026/08 の記録"] {
        let mut server = Server::new_async().await;
        let created_body = format!(
            r#"{{"id":"NEW_DIR_ID","name":{},"mimeType":"application/vnd.google-apps.folder"}}"#,
            serde_json::Value::String(name.to_string())
        );
        let m = server
            .mock("POST", "/files")
            .match_body(Matcher::Json(serde_json::json!({
                "name": name,
                "mimeType": "application/vnd.google-apps.folder",
                "parents": ["PARENT_ID"],
            })))
            .with_status(200)
            .with_body(created_body)
            .expect(1)
            .create_async()
            .await;

        let url = server.url();
        let client = client();
        let provider = GoogleDriveProvider::create();
        let created = provider
            .create_dir(&http!(client, url), Path::new("gdrive://PARENT_ID"), name)
            .await
            .unwrap_or_else(|e| panic!("create_dir({name:?}) が失敗した: {e}"));

        assert_eq!(created, PathBuf::from("NEW_DIR_ID"), "名前: {name:?}");
        m.assert_async().await;
    }
}

/// 親の綴りが空ならマイドライブのルート（`root`）へ作る（従来からの既定）。
///
/// 割り戻しをやめた後もこのフォールバックが残っていることを固定する——`parent()` が `None` を
/// 返すかどうかで決めていた分岐を、`extract_file_id` の結果が空かどうかへ移してある。
#[tokio::test]
async fn create_dir_falls_back_to_the_drive_root_when_the_parent_is_empty() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files")
        .match_body(Matcher::Json(serde_json::json!({
            "name": "sub",
            "mimeType": "application/vnd.google-apps.folder",
            "parents": ["root"],
        })))
        .with_status(200)
        .with_body(r#"{"id":"NEW","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .create_dir(&http!(client, url), Path::new(""), "sub")
        .await
        .expect("create_dir should succeed");
    m.assert_async().await;
}

/// 名前が空なら往復せずに弾く（作る先の無い要求を Drive へ投げない）。
#[tokio::test]
async fn create_dir_rejects_an_empty_name_without_a_round_trip() {
    let mut server = Server::new_async().await;
    let never = server.mock("POST", "/files").expect(0).create_async().await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let err = provider
        .create_dir(&http!(client, url), Path::new("PARENT_ID"), "")
        .await
        .expect_err("名前が無ければ失敗すること");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "InvalidPath で返ること: {err:?}"
    );
    never.assert_async().await;
}

/// `resolve_existing`（WritableFileSystem 経由）は最小応答 `{"files":[{"id":...}]}`
/// （fields=files(id) に対し name/mimeType を含まない）を parse し、実 id を返す。
/// DriveFile で受けると JSON parse error になるため #455 のレビュー指摘 P1 の回帰防止。
#[test]
fn test_resolve_existing_matches_name() {
    let mut server = Server::new();
    // name フィルタークエリ（`name = 'foo.txt'`）を含むことだけを緩く確認する。
    // 要求フィールドは一覧と同じ（#1153 で `files(id)` から拡張）ので、応答も一覧と同形。
    let _found = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*name.*foo.txt".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"REAL_FILE_ID","name":"foo.txt","mimeType":"text/plain"}]}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing(Path::new("PARENT_ID"), "foo.txt")
        .expect("resolve_existing should succeed on minimal id response");
    assert_eq!(found, Some(PathBuf::from("REAL_FILE_ID")));
}

/// 衝突検出の `q` は**バックスラッシュも潰す**（#1855。実機で発見）。
///
/// Drive は `q` の文字列リテラルで `\` をエスケープ文字として読む。`x\y` をそのまま埋めると
/// `name = 'x\y'` になり、`\y` が不正なエスケープとして **400 Invalid Value** が返る（実測
/// 2026-08-25、実アカウント）。ここは `\` を名前に持てる FS なので、到達するのは特殊な話では
/// ない——**その名前のフォルダーを最初にコピーしようとした 1 回**で出る。
///
/// 測るのは綴りではなく**送り出された `q`**（percent-encode 後）。`%5C%5C` が 1 つに戻れば
/// 落ちる。両方入りの `a\'b` も見るのは、退避の順序が逆だと `\\'` になってリテラルが閉じるため
/// （`escape_drive_literal` の単体テストと同じ関心を、実際の要求の側からも縛る）。
#[test]
fn resolve_existing_escapes_backslashes_in_the_name() {
    // (名前, `q` に現れるべき percent-encode 済みリテラル)
    for (name, encoded) in [
        (r"x\y", "%27x%5C%5Cy%27"),
        (r"a\'b", "%27a%5C%5C%5C%27b%27"),
    ] {
        let mut server = Server::new();
        let m = server
            .mock("GET", Matcher::Regex(format!(r"^/files\?q=.*{encoded}")))
            .with_status(200)
            .with_body(r#"{"files":[{"id":"HIT","name":"n","mimeType":"text/plain"}]}"#)
            .expect(1)
            .create();

        let fs = create_test_fs(&server.url());
        let found = fs
            .resolve_existing(Path::new("PARENT_ID"), name)
            .unwrap_or_else(|e| panic!("resolve_existing({name:?}) が失敗した: {e}"));
        assert_eq!(found, Some(PathBuf::from("HIT")), "名前: {name:?}");
        m.assert();
    }
}

/// 同名が存在しない場合は `None` を返す。
#[test]
fn test_resolve_existing_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let missing = fs
        .resolve_existing(Path::new("PARENT_ID"), "missing.txt")
        .expect("resolve_existing should succeed on empty result");
    assert_eq!(missing, None);
}

/// `rename` は `PATCH /files/{id}`（単一エンドポイント）で名前を更新する。
/// `gdrive://{id}` を裸 id に正規化する（#462）。
///
/// 現在の更新日時が読めなかったときは **`name` だけを送る**（#1845）。載せる値が無いことを
/// 理由に現在時刻で埋めると、「日時が揃っている」ように見えて実際は改名時刻を書いただけになる
/// （`copy_one` の同じ規約）。
#[tokio::test]
async fn test_rename_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed.txt" })))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"renamed.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .rename(
            &http!(client, url),
            Path::new("gdrive://ABC"),
            "renamed.txt",
            None,
        )
        .await
        .expect("rename should normalize gdrive:// to bare id");
    m.assert_async().await;
}

/// **改名は更新日時を進めるので、同じ PATCH に現在の日時を載せて打ち消す**（#1845）。
///
/// 実測 2026-08-23: `{"name":...}` だけの PATCH で `modifiedTime` が現在時刻になり、同じ body に
/// `modifiedTime` を足すと保たれた。改名のあとに `update_modified_time` を撃つ形でも結果は
/// 同じだが 1 往復増えるので、**PATCH は 1 本**であることまで見張る。
#[tokio::test]
async fn test_rename_carries_the_current_modified_time_in_the_same_patch() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "renamed.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"renamed.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .rename(
            &http!(client, url),
            Path::new("gdrive://ABC"),
            "renamed.txt",
            Some(gd_modified_time()),
        )
        .await
        .expect("rename should succeed");
    m.assert_async().await;
}

/// `delete_one` は `DELETE /files/{id}`（単一エンドポイント）で削除する。
#[tokio::test]
async fn test_delete_one_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("DELETE", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("gdrive://ABC"))
        .await
        .expect("delete_one should succeed");
    m.assert_async().await;
}

/// `move_one` は複数親モデル: 現在の親を GET し、`addParents`/`removeParents` で付け替える。
#[tokio::test]
async fn test_move_one_multi_parent() {
    let mut server = Server::new_async().await;
    // 現在の親取得（fields=parents）
    let _get = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/20\?fields=parents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"parents":["OLD_PARENT"]}"#)
        .create_async()
        .await;
    // 付け替え PATCH: addParents=NEW_PARENT, removeParents=OLD_PARENT
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/20".to_string()))
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("addParents".into(), "NEW_PARENT".into()),
            Matcher::UrlEncoded("removeParents".into(), "OLD_PARENT".into()),
        ]))
        .with_status(200)
        .with_body(r#"{"id":"20"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("gdrive://20"),
            Path::new("NEW_PARENT"),
            None,
            None,
        )
        .await
        .expect("move_one should re-parent");
    patch.assert_async().await;
}

/// `update_modified_time` も `gdrive://{id}` を裸 id に正規化して `PATCH /files/{id}` する（#462）。
#[tokio::test]
async fn test_update_modified_time_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // 裸 id `/files/ABC` のみにマッチ。剥がし損ねると `/files/gdrive://ABC` でマッチせず失敗する。
    let mock = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"foo.txt","mimeType":"text/plain"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("gdrive://ABC"),
            std::time::SystemTime::UNIX_EPOCH,
        )
        .await
        .expect("update_modified_time should normalize gdrive:// to bare id");
    mock.assert_async().await;
}

/// サイズ不明 × 書き込み量が `SESSION_CHUNK_SIZE` の倍数でも、最終チャンクへの
/// `308 Resume Incomplete`（＝未完了）を成功扱いしない（#1553 の回帰防止）。
///
/// 旧実装は終端をチャネル切断から推測しており、倍数のときは決定的に `is_last=false` に
/// 外していた。GD は `is_last=false` の 308 を「中間チャンク受理」とみなすため、
/// **未完了のアップロードが成功として通っていた**。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_session_rejects_308_on_last_chunk_of_exact_multiple() {
    use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;
    use std::io::Write as _;

    let mut server = Server::new_async().await;
    let session_url = format!("{}/resumable-session", server.url());
    let _sess = server
        .mock(
            "PATCH",
            Matcher::Regex(r"^/upload/drive/v3/files/".to_string()),
        )
        .with_status(200)
        .with_header("Location", &session_url)
        .create_async()
        .await;

    let total = SESSION_CHUNK_SIZE * 2;
    // 中間チャンク（総サイズ未確定）: 308 は受理・継続。
    let first = server
        .mock("PUT", "/resumable-session")
        .match_header(
            "content-range",
            format!("bytes 0-{}/*", SESSION_CHUNK_SIZE - 1).as_str(),
        )
        .with_status(308)
        .expect(1)
        .create_async()
        .await;
    // 最終チャンク: 総サイズが確定し、308 なら未完了 → 失敗。
    let last = server
        .mock("PUT", "/resumable-session")
        .match_header(
            "content-range",
            format!("bytes {}-{}/{}", SESSION_CHUNK_SIZE, total - 1, total).as_str(),
        )
        .with_status(308)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = GoogleDriveProvider::create();
        // size_hint = None → セッション経路（4 MB 超かもしれない側へ倒す契約）。
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("gdrive://F1"),
                None,
                None,
                None,
            )
            .expect("open_write should start a resumable session");
        let result = writer
            .write_all(&vec![b'x'; total])
            .and_then(|()| writer.flush());
        assert!(
            result.is_err(),
            "最終チャンクの 308 は未完了なので失敗として伝わるべき"
        );
    })
    .await
    .expect("blocking upload task should not panic");

    first.assert_async().await;
    last.assert_async().await;
}

// ─── 進捗表示名（FS レベル、件数ループ経由）──────────────────────────────────────

/// 削除の進捗コールバックには file_id ではなく呼び出し元が渡した実名を載せる（#467）。
/// GD はフラットな `gdrive://{id}` パスから実名を導けないため、引き回した名前を使う。
#[test]
fn test_delete_items_uses_provided_display_name() {
    let mut server = Server::new();
    let _m = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC"}"#)
        .create();

    let fs = create_test_fs(&server.url());

    let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let captured_cb = captured.clone();
    let cb = move |info: crate::domain::file_system::ProgressInfo| {
        captured_cb.lock().unwrap().push(info.current_item_name);
    };

    let paths = vec![PathBuf::from("gdrive://ABC")];
    let names = vec!["写真.png".to_string()];
    fs.delete_items(&paths, Some(&names), None, Some(&cb), None)
        .expect("delete_items should succeed");

    assert_eq!(
        captured.lock().unwrap().as_slice(),
        &["写真.png".to_string()]
    );
}

/// names が無い場合は従来どおり file_id をフォールバック表示する（#467 の後方互換）。
#[test]
fn test_delete_items_falls_back_to_file_id_without_names() {
    let mut server = Server::new();
    let _m = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC"}"#)
        .create();

    let fs = create_test_fs(&server.url());

    let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let captured_cb = captured.clone();
    let cb = move |info: crate::domain::file_system::ProgressInfo| {
        captured_cb.lock().unwrap().push(info.current_item_name);
    };

    let paths = vec![PathBuf::from("gdrive://ABC")];
    fs.delete_items(&paths, None, None, Some(&cb), None)
        .expect("delete_items should succeed");

    assert_eq!(captured.lock().unwrap().as_slice(), &["ABC".to_string()]);
}

/// `DELETE /files/{id}` は trash をバイパスするため、恒久削除を宣言する（#862）。
#[test]
fn test_declares_permanent_delete() {
    assert!(GoogleDriveProvider::create().deletes_permanently());
}

/// 通常削除は trash へ送って戻せる（#2712）。ID が変わらないので復元できる。
#[test]
fn test_declares_restorable_trash() {
    assert!(GoogleDriveProvider::create().trashes_restorably());
    let server = Server::new();
    assert!(create_test_fs(&server.url()).supports_trash_restore());
}

/// 通常削除は `DELETE` でなく `PATCH {"trashed":true}`。戻りは `trash == src`（#2712）。
/// 恒久のままなら DELETE が呼ばれ、trashed が空なら Undo の材料が無い。
#[test]
fn delete_items_partial_trashes_instead_of_deleting() {
    let mut server = Server::new();
    let patch = server
        .mock("PATCH", "/files/A")
        .match_body(Matcher::Json(serde_json::json!({ "trashed": true })))
        .with_status(200)
        .with_body(r#"{"id":"A"}"#)
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/A").expect(0).create();

    let fs = create_test_fs(&server.url());
    let p = PathBuf::from("gdrive://A");
    let (outcome, result) =
        fs.delete_items_partial(std::slice::from_ref(&p), None, None, None, None);

    result.expect("trash should succeed");
    patch.assert();
    delete.assert();
    assert_eq!(
        outcome.trashed,
        vec![crate::domain::file_system::TrashedItem {
            src: p.clone(),
            trash: p.clone()
        }]
    );
    assert_eq!(outcome.deleted, vec![p]);
}

/// 完全削除（`delete_items_permanently_partial`）は trash に化けず `DELETE` を送る（#2712）。
#[test]
fn delete_items_permanently_partial_sends_delete_not_trash() {
    let mut server = Server::new();
    let delete = server
        .mock("DELETE", "/files/A")
        .with_status(204)
        .expect(1)
        .create();
    let patch = server.mock("PATCH", "/files/A").expect(0).create();

    let fs = create_test_fs(&server.url());
    let p = PathBuf::from("gdrive://A");
    let (outcome, result) =
        fs.delete_items_permanently_partial(std::slice::from_ref(&p), None, None, None, None);

    result.expect("permanent delete should succeed");
    delete.assert();
    patch.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![p]);
}

/// 完全削除（`delete_items_permanently`）も trash に化けず `DELETE` を送る（#2712）。
/// 既定実装は `delete_items`（trash）へ委譲するので、override が外れると落ちる。
#[test]
fn delete_items_permanently_sends_delete_not_trash() {
    let mut server = Server::new();
    let delete = server
        .mock("DELETE", "/files/A")
        .with_status(204)
        .expect(1)
        .create();
    let patch = server.mock("PATCH", "/files/A").expect(0).create();

    let fs = create_test_fs(&server.url());
    fs.delete_items_permanently(&[PathBuf::from("gdrive://A")], None, None, None, None)
        .expect("permanent delete should succeed");

    delete.assert();
    patch.assert();
}

/// 復元は各項目に `PATCH {"trashed":false}`（#2712）。
#[test]
fn restore_trashed_untrashes_each_item() {
    let mut server = Server::new();
    let a = server
        .mock("PATCH", "/files/A")
        .match_body(Matcher::Json(serde_json::json!({ "trashed": false })))
        .with_status(200)
        .with_body(r#"{"id":"A"}"#)
        .expect(1)
        .create();
    let b = server
        .mock("PATCH", "/files/B")
        .match_body(Matcher::Json(serde_json::json!({ "trashed": false })))
        .with_status(200)
        .with_body(r#"{"id":"B"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) =
        fs.restore_trashed(&ti(&["gdrive://A", "gdrive://B"]), None, None, None);

    result.expect("restore should succeed");
    a.assert();
    b.assert();
    assert_eq!(outcome.restored, ps(&["gdrive://A", "gdrive://B"]));
    assert!(outcome.gone.is_empty());
}

fn ps(v: &[&str]) -> Vec<PathBuf> {
    v.iter().map(PathBuf::from).collect()
}

/// `trash == src` の `TrashedItem` 列（Google Drive の形）。
fn ti(v: &[&str]) -> Vec<TrashedItem> {
    v.iter()
        .map(|p| TrashedItem {
            src: PathBuf::from(p),
            trash: PathBuf::from(p),
        })
        .collect()
}

/// 1 件目が（404 以外で）失敗しても 2 件目を続け、戻せた分だけ `restored`、失敗した項目は
/// どちらにも入れず（再試行できる）、最初の失敗を返す（#2712）。
#[test]
fn restore_trashed_continues_past_a_failure() {
    let mut server = Server::new();
    let a = server
        .mock("PATCH", "/files/A")
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"message":"forbidden"}}"#)
        .expect(1)
        .create();
    let b = server
        .mock("PATCH", "/files/B")
        .match_body(Matcher::Json(serde_json::json!({ "trashed": false })))
        .with_status(200)
        .with_body(r#"{"id":"B"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) =
        fs.restore_trashed(&ti(&["gdrive://A", "gdrive://B"]), None, None, None);

    a.assert();
    b.assert();
    assert_eq!(outcome.restored, ps(&["gdrive://B"]));
    assert!(
        outcome.gone.is_empty(),
        "一時的な失敗を「無い」と確定しない"
    );
    assert!(result.is_err());
}

/// untrash の 404 はごみ箱からも無い項目＝`gone`（`PathNotFound`）。200 の項目は `restored`（#2712）。
#[test]
fn restore_trashed_reports_404_as_gone() {
    let mut server = Server::new();
    let a = server
        .mock("PATCH", "/files/A")
        .with_status(404)
        .with_body(r#"{"error":{"code":404,"message":"not found"}}"#)
        .expect(1)
        .create();
    let b = server
        .mock("PATCH", "/files/B")
        .with_status(200)
        .with_body(r#"{"id":"B"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) =
        fs.restore_trashed(&ti(&["gdrive://A", "gdrive://B"]), None, None, None);

    a.assert();
    b.assert();
    assert_eq!(outcome.gone, ps(&["gdrive://A"]));
    assert_eq!(outcome.restored, ps(&["gdrive://B"]));
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
}

/// `src` と `trash` が違う項目では、復元の PATCH は鍵（`trash`）だけを叩き、実績も鍵で返す（#2713）。
/// 落ちる条件: `src` を叩く・`restored` に `src` を積む実装。
/// （GD は `untrash_one` が `src` を使わないので、`src` だけ別の ID を渡して区別する。`src` が
/// 届くこと自体は `rest_cloud_filesystem::trash_key_tests` の stub provider が確かめる。）
#[test]
fn restore_trashed_passes_origin_and_reports_by_key() {
    let mut server = Server::new();
    let key = server
        .mock("PATCH", "/files/KEY")
        .match_body(Matcher::Json(serde_json::json!({ "trashed": false })))
        .with_status(200)
        .with_body(r#"{"id":"KEY"}"#)
        .expect(1)
        .create();
    let origin = server
        .mock("PATCH", "/files/ORIGIN")
        .with_status(200)
        .with_body(r#"{"id":"ORIGIN"}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.restore_trashed(
        &[TrashedItem {
            src: PathBuf::from("gdrive://ORIGIN"),
            trash: PathBuf::from("gdrive://KEY"),
        }],
        None,
        None,
        None,
    );

    result.expect("restore should succeed");
    key.assert();
    origin.assert();
    assert_eq!(outcome.restored, ps(&["gdrive://KEY"]));
    assert!(outcome.gone.is_empty());
}

/// キャンセルが立っていれば 1 件も PATCH せず、実績は空で `OperationCancelled`（#2712）。
#[test]
fn restore_trashed_stops_on_cancel() {
    let mut server = Server::new();
    let any = server
        .mock("PATCH", Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"A"}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let (outcome, result) = fs.restore_trashed(
        &ti(&["gdrive://A", "gdrive://B"]),
        None,
        None,
        Some(&cancel),
    );

    any.assert();
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    assert!(matches!(result, Err(AppError::OperationCancelled)));
}

// ─── 外部オープン（#858）─────────────────────────────────────────────────────

/// ブラウザー用 URL は `files.get` の `webViewLink` をそのまま使う。
/// ID からの合成（`open?id=`）ではドキュメント種別ごとの正しいエディター URL にならない。
#[test]
fn browser_url_uses_web_view_link() {
    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .match_query(Matcher::UrlEncoded(
            "fields".into(),
            "id,name,mimeType,webViewLink".into(),
        ))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"id":"ABC","name":"q4.xlsx","mimeType":"application/vnd.ms-excel",
                "webViewLink":"https://docs.google.com/spreadsheets/d/ABC/edit?usp=drivesdk"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let url = fs.browser_url(&PathBuf::from("gdrive://ABC")).unwrap();

    assert_eq!(
        url,
        "https://docs.google.com/spreadsheets/d/ABC/edit?usp=drivesdk"
    );
    m.assert();
}

/// `webViewLink` が返らない項目は無反応にせずエラーにする（呼び出し元がトーストで知らせる）。
#[test]
fn browser_url_errors_without_web_view_link() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"ABC","name":"q4.xlsx","mimeType":"application/vnd.ms-excel"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(fs.browser_url(&PathBuf::from("gdrive://ABC")).is_err());
}

/// Google Drive は Office 直リンクを持たないため、実行は必ずブラウザー経路へ落ちる（#858）。
/// `document_url` は API を叩かずに即 `Err` であること（無駄な往復を作らない）。
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://www.googleapis.com/drive/v3");
    assert!(fs.document_url(&PathBuf::from("gdrive://ABC")).is_err());
}

// ─── 同一アカウント内 copy/move の衝突解決（#1153）──────────────────────────
//
// `supports_native_transfer()` が既定 `true` のため、この経路は共通層の
// `cross_fs_copy_items`（＝競合を尋ねる場所）を通らない。Google Drive は**同一フォルダー内の
// 同名を許す**ので、検出しないと衝突はエラーにすらならず黙って同名が 2 つできる。

/// 宛先 `PARENT_ID` 直下の name フィルター検索（`pageSize=1`）。`a.txt` が id `9` で既に居る。
fn gd_conflict_probe(server: &mut Server) -> mockito::Mock {
    server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .expect_at_least(1)
        .create()
}

/// 比較材料（#801）とコピーへ引き継ぐ更新日時（#1835）のためのコピー元取得。
///
/// `modifiedTime` は**転送時刻と紛れない過去**にしてある。現在時刻に近い値だと、実装が
/// 出所を見ずに `now` を入れても本文の照合が通ってしまう。
fn gd_source_metadata(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"10","name":"a.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"}"#,
        )
        .create()
}

/// [`gd_source_metadata`] が申告している更新日時を、Drive の body に載る綴りで書いたもの。
const GD_SOURCE_MODIFIED: &str = "2001-02-03T04:05:06+00:00";

/// [`GD_SOURCE_MODIFIED`] と同じ時刻の [`std::time::SystemTime`]（provider を直接呼ぶ試験用）。
fn gd_modified_time() -> std::time::SystemTime {
    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106)
}

/// 上書きを選んだら、Google Drive の copy に replace 相当が無いので**既存 id を削除してから**
/// コピーする（削除しないと同名が 2 つ残る）。
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    // 1 回目の name 検索（衝突検出）は既存だけを返す。
    let probe = gd_conflict_probe(&mut server).expect(1);
    let _src = gd_source_metadata(&mut server);
    // 一時名の空きを見るための列挙。
    let _listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a.txt.nextfiler-replacing",
            // 上書きも一時名で作った**新しいオブジェクト**なので、日時は載せないと転送時刻になる。
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt.nextfiler-replacing","mimeType":"text/plain"}"#)
        .expect(1)
        .create();
    // 2 回目の name 検索は転送後なので一時名の実体が返る（mockito は生成順に、expect を
    // 使い切ったモックから次のモックへ移る）。
    let placed = server
        .mock("GET", Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()))
        .with_status(200)
        // **置かれた実体が申告する日時は転送時刻**にしてある。ここを出所と同じ値にすると、
        // 「置かれた実体を読んで戻す」実装でもテストが通ってしまう——実アカウントではその形が
        // 上書き移動で破れた（`move_one` が一時名を載せる＝運んだ時点でもう飛んでいる）。
        .with_body(
            r#"{"files":[{"id":"100","name":"a.txt.nextfiler-replacing","mimeType":"text/plain","modifiedTime":"2026-08-23T10:00:00Z"}]}"#,
        )
        .expect(1)
        .create();
    let delete = server
        .mock("DELETE", "/files/9")
        .with_status(204)
        .expect(1)
        .create();
    // **リネームが更新日時を進める**（実測 2026-08-23: Drive の `PATCH {name}` は
    // `modifiedTime` を現在時刻にする）ので、出所の日時を同じ PATCH に載せて打ち消す
    // （#1835 / #1845）。載せないと「宛先に同名が有るかどうか」だけで同じコピーの結果が割れる。
    // **PATCH は 1 本**——名前を据えてから戻す 2 往復にはしない。
    let rename = server
        .mock("PATCH", Matcher::Regex(r"^/files/100".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "a.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    // フラット id なので実名は呼び出し元が引き回す `names` から取る（#467）。
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    probe.assert();
    copy.assert();
    placed.assert();
    delete.assert();
    rename.assert();
    assert!(conflict.overwrote());
}

/// 出所の更新日時が読めないときは、**改名の PATCH に日時を載せない**（#1835 / #1845）。
///
/// 上書きの後始末は改名で日時を飛ばすが、載せるべき値が無いなら**現在時刻で埋めない**——
/// 埋めると「出所と同じ日時になっている」ように見えて、実際は転送時刻を書き込んだだけになる
/// （ストリーミング経路の「出所が日時を返さない場合も何もしない」と同じ規約）。
#[test]
fn copy_items_overwrite_sends_no_timestamp_when_the_source_is_unreadable() {
    let mut server = Server::new();
    let _probe = gd_conflict_probe(&mut server);
    // 比較材料の取得も更新日時の取得も、この 1 本の失敗に落ちる。
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"message":"boom"}}"#)
        .create();
    let _listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["PARENT_ID"],
            "name": "a.txt.nextfiler-replacing",
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt.nextfiler-replacing","mimeType":"text/plain"}"#)
        .expect(1)
        .create();
    let _placed = server
        .mock("GET", Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"files":[{"id":"100","name":"a.txt.nextfiler-replacing","mimeType":"text/plain","modifiedTime":"2026-08-23T10:00:00Z"}]}"#,
        )
        .expect(1)
        .create();
    let _delete = server.mock("DELETE", "/files/9").with_status(204).create();
    let rename = server
        .mock("PATCH", Matcher::Regex(r"^/files/100".to_string()))
        .match_body(Matcher::Json(serde_json::json!({ "name": "a.txt" })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();
    // 日時を載せた PATCH が 1 本も出ないこと。`rename` が先に作られているので、
    // `{"name":"a.txt"}` だけの本文はそちらへ吸われる——ここに来るのは日時を足した本文だけ。
    let timestamped = server
        .mock("PATCH", Matcher::Regex(r"^/files/100".to_string()))
        .match_body(Matcher::Regex("modifiedTime".to_string()))
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed even without the source timestamp");

    copy.assert();
    rename.assert();
    timestamped.assert();
}

/// 「両方残す」は `resolve_duplicate_name` で決めた別名を copy の `name` に載せる。
/// 空き名の判定は宛先フォルダーの列挙（`pageSize=1000`）で行う。
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _probe = gd_conflict_probe(&mut server);
    let _src = gd_source_metadata(&mut server);
    let listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a~1.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    listing.assert();
    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// **名前を変えない移動には往復を足さない**（#1835）。
///
/// 移動そのものは親の付け替えだけで更新日時を動かさない（実測 2026-08-23）。日時が動くのは
/// `name` を載せたとき——「両方残す」と上書きの一時名——だけなので、素の移動で出所を引くのは
/// 純粋な無駄になる。**見張るのは「引かないこと」**（`expect(0)`）で、引いてから捨てる実装は
/// 送信内容だけを見ていても緑のまま通る。
#[test]
fn move_items_without_conflict_spends_no_extra_round_trip() {
    let mut server = Server::new();
    let _probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    // `get_metadata` は `fields=id,name,...` を要求する。`fields=parents`（移動が引く現在の親）
    // とは別物なので、この正規表現で分けられる。
    let metadata = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=id".to_string()))
        .expect(0)
        .create();
    let _parents = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/10\?fields=parents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"parents":["OLD_PARENT"]}"#)
        .create();
    let patch = server
        .mock(
            "PATCH",
            Matcher::Regex(r"^/files/10\?.*addParents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"id":"10"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");

    metadata.assert();
    patch.assert();
}

/// **上書き移動でも更新日時を守る**（#1835）。
///
/// 移動そのものは親の付け替えなので日時を動かさない（実測 2026-08-23: `addParents` /
/// `removeParents` の PATCH は `modifiedTime` を保つ）。動かすのは**上書きの後始末の改名**で、
/// Drive の `PATCH {name}` は `modifiedTime` を現在時刻へ進める。つまり「宛先に同名が有る」
/// ときだけ、運んだファイルの日時が移動時刻に化ける。
#[test]
fn move_items_overwrite_keeps_the_modified_time_through_the_rename() {
    let mut server = Server::new();
    let probe = gd_conflict_probe(&mut server).expect(1);
    let _src = gd_source_metadata(&mut server);
    let _listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .create();
    let _parents = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/10\?fields=parents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"parents":["OLD_PARENT"]}"#)
        .create();
    // 一時名で親を付け替える（＝移動の本体）。
    let moved = server
        .mock(
            "PATCH",
            Matcher::Regex(r"^/files/10\?.*addParents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"id":"10"}"#)
        .expect(1)
        .create();
    // 転送後の一時名の実体。**移動なので id は出所と同じ**だが、日時は既に転送時刻へ飛んで
    // いる——一時名での移動は `name` を同じ PATCH に載せる＝改名でもあるため（実測）。
    // ここを読んで戻す実装では直らないことを、この値が固定する。
    let placed = server
        .mock("GET", Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"files":[{"id":"10","name":"a.txt.nextfiler-replacing","mimeType":"text/plain","modifiedTime":"2026-08-23T10:00:00Z"}]}"#,
        )
        .expect(1)
        .create();
    let delete = server
        .mock("DELETE", "/files/9")
        .with_status(204)
        .expect(1)
        .create();
    // 出所の日時は**改名と同じ PATCH** に載る（#1845）。名前を据えてから戻す 2 往復ではない。
    let rename = server
        .mock("PATCH", Matcher::Regex(r"^/files/10$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "a.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"10","name":"a.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("overwrite move should succeed");

    probe.assert();
    moved.assert();
    placed.assert();
    delete.assert();
    rename.assert();
}

/// 移動の「両方残す」は親の付け替え PATCH のボディに `name` を載せて 1 往復で済ませる。
///
/// **`name` を載せた時点で改名でもある**ので、出所の更新日時を同じボディに載せる（#1835。
/// 実測 2026-08-23: 親の付け替えだけなら日時は保たれるのに、`name` を足すと現在時刻になる。
/// 同じボディへ `modifiedTime` を足せば保たれることも実測した＝往復は増えない）。
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _probe = gd_conflict_probe(&mut server);
    let _src = gd_source_metadata(&mut server);
    let _listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"a.txt","mimeType":"text/plain","size":"2"}]}"#)
        .create();
    // 現在の親取得（fields=parents）
    let _parents = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/10\?fields=parents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"parents":["OLD_PARENT"]}"#)
        .create();
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/10".to_string()))
        // ボディ照合に `Matcher::Json` は使わない——`name` を載せ損ねると PATCH のボディが
        // 空になり、mockito 側の JSON パースが `unwrap()` で panic してテストプロセスごと
        // 落ちる（「不一致」で済まない）。
        // 日時は `+00:00` の `+` が正規表現のメタ文字なので、オフセットの手前までを見る。
        .match_body(Matcher::AllOf(vec![
            Matcher::Regex(r#""name"\s*:\s*"a~1\.txt""#.to_string()),
            Matcher::Regex(r#""modifiedTime"\s*:\s*"2001-02-03T04:05:06"#.to_string()),
        ]))
        .with_status(200)
        .with_body(r#"{"id":"10"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    patch.assert();
}

/// 衝突が無ければ削除も別名も挟まず、**出所の更新日時を載せた** copy 1 本で済む（#1153 / #1835）。
///
/// `files.copy` は新しいオブジェクトを作るので、`modifiedTime` を送らなければ Drive が
/// コピー時刻を入れる。この経路はネイティブ転送で `cross_fs_copy_items` を通らないため、
/// #1827 の書き戻しは走らない——ここで載せなければ日時は失われる。
///
/// 本文は `Matcher::Json`（完全一致）で見る。`PartialJson` だと余計なフィールドが増えても
/// 気付けない。
#[test]
fn copy_items_without_conflict_sends_plain_copy() {
    let mut server = Server::new();
    let probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect(1)
        .create();
    // 衝突が無い＝比較材料は要らないので、この取得は**更新日時のためだけ**に走る。
    let src = gd_source_metadata(&mut server).expect(1);
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["PARENT_ID"],
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    probe.assert();
    src.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// 出所の更新日時が読めなくても**コピーは成功させる**（#1835）。
///
/// バイトはこれから運ぶのに、日時の材料が揃わないことを理由に「コピーに失敗しました」を
/// 出すのは事実に反する（#1486 / #1827 の書き戻しがベストエフォートなのと同じ）。日時を
/// 持たない出所（`modifiedTime` を返さない項目）も同じ扱いで、**現在時刻では埋めない**。
#[test]
fn copy_items_still_copies_when_the_source_modified_time_is_unreadable() {
    let mut server = Server::new();
    let _probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    let src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"message":"boom"}}"#)
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["PARENT_ID"],
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed even without the source timestamp");

    src.assert();
    copy.assert();
}

// ─── フォルダーの階層再現コピー（#1844）─────────────────────────────────────
//
// Drive の `files.copy` はフォルダーを受け付けない（実測 2026-08-23・実アカウント:
// `403 {"errors":[{"reason":"cannotCopyFile"}]}`）。`copies_folders()` を偽にして、共通層に
// **器の作成＋配下 1 件ずつのコピー**へ置き換えさせる。バイトはサーバー側に留まる。

/// フォルダーの JSON 本文を組み立てる（一覧・メタデータの応答用）。
fn gd_folder(id: &str, name: &str) -> String {
    gd_folder_at(id, name, "2001-02-03T04:05:06Z")
}

/// [`gd_folder`] の更新日時を指定する版。器ごとに別の値を持たせて、**どの器へどの日時が
/// 渡ったか**まで測るのに使う（#1854）。
fn gd_folder_at(id: &str, name: &str, modified: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","modifiedTime":"{modified}"}}"#
    )
}

/// UNIX epoch からの秒で [`std::time::SystemTime`] を作る。
fn gd_time(secs: u64) -> std::time::SystemTime {
    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

/// `parent_id` 直下の列挙（`pageSize=1000`）。衝突検出の name フィルター（`pageSize=1`）とは
/// URL の末尾で見分けが付くので、同じ `/files` でも取り違えない。
fn gd_children(server: &mut Server, parent_id: &str, body: &str) -> mockito::Mock {
    server
        .mock(
            "GET",
            Matcher::Regex(format!(r"^/files\?q=%27{parent_id}%27.*pageSize=1000")),
        )
        .with_status(200)
        .with_body(format!(r#"{{"files":[{body}]}}"#))
        .expect(1)
        .create()
}

/// `POST /files` の器の作成。**本文は完全一致で見る**——`PartialJson` だと `modifiedTime` が
/// 紛れ込んでも気付けない（下記 `copy_items_creates_the_folder_without_a_modified_time`）。
fn gd_create_dir(
    server: &mut Server,
    name: &str,
    parent_id: &str,
    created_id: &str,
) -> mockito::Mock {
    server
        .mock("POST", "/files")
        .match_body(Matcher::Json(serde_json::json!({
            "name": name,
            "mimeType": "application/vnd.google-apps.folder",
            "parents": [parent_id],
        })))
        .with_status(200)
        .with_body(gd_folder(created_id, name))
        .expect(1)
        .create()
}

/// 衝突なし（宛先に同名が無い）を返す name フィルター検索。
fn gd_no_conflict(server: &mut Server) -> mockito::Mock {
    server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect_at_least(1)
        .create()
}

/// **フォルダーのコピーは `files.copy` を撃たず、器を作って配下を再現する**（#1844）。
///
/// 実測 2026-08-23（実アカウント）: `POST /files/{folderId}/copy` は 403 `cannotCopyFile`。
/// ファイルは #1835 で日時まで含めて運べるようになったが、フォルダーはそもそも運べなかった。
///
/// **`POST /files/10/copy` に `.expect(0)` を置くのが要点**——「器を作った」ことだけを見ていると、
/// 器を作ってから copy も撃つ実装（＝失敗する）が緑のまま通る。
///
/// 配下のファイルには**列挙が返した更新日時をそのまま載せる**（#1835）。ここは往復ゼロで
/// 満たせる——`copy_one` へ渡す値は既に一覧の `FileItem` が持っている。
#[test]
fn copy_items_reproduces_a_folder_instead_of_copying_it() {
    let mut server = Server::new();
    let probe = gd_no_conflict(&mut server);
    let src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .expect(1)
        .create();
    // フォルダーそのものを copy しようとしないこと。
    let folder_copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let sub = gd_create_dir(&mut server, "sub", "200", "201");
    let list_root = gd_children(
        &mut server,
        "10",
        concat!(
            r#"{"id":"21","name":"memo.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"},"#,
            r#"{"id":"22","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#,
        ),
    );
    let list_sub = gd_children(
        &mut server,
        "22",
        r#"{"id":"31","name":"deep.txt","mimeType":"text/plain","size":"3","modifiedTime":"2003-04-05T06:07:08Z"}"#,
    );
    let copy_memo = server
        .mock("POST", "/files/21/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["200"],
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"210","name":"memo.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();
    let copy_deep = server
        .mock("POST", "/files/31/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["201"],
            "modifiedTime": "2003-04-05T06:07:08+00:00",
        })))
        .with_status(200)
        .with_body(r#"{"id":"310","name":"deep.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("フォルダーのコピーが成功すること");

    probe.assert();
    src.assert();
    folder_copy.assert();
    root.assert();
    sub.assert();
    list_root.assert();
    list_sub.assert();
    copy_memo.assert();
    copy_deep.assert();
}

/// **名前に `/` を含むフォルダーもコピーできる**（#1855）。
///
/// #1844 の階層再現コピーは「器を作って配下を 1 件ずつ運ぶ」形なので、器の作成がそのまま
/// `create_dir` を通る。連結してから割り戻していたころは、Drive の Web UI で作られた `a/b` を
/// NextFiler でコピーすると `{"name":"b","parents":["PARENT_ID/a"]}` になり 404 で落ちていた。
///
/// ここが `copy_tree` にとって**唯一の実入口**——`copy_one` はフォルダーを 403 で拒むので
/// （`copies_folders()` が偽）、器は必ず `create_dir` で作られる。配下のファイルが器の実 id
/// （`200`）を親としてコピーされるところまで見るのは、親 id が壊れていれば配下も道連れになる
/// から。
#[test]
fn copy_items_reproduces_a_folder_whose_name_contains_a_separator() {
    let mut server = Server::new();
    let probe = gd_no_conflict(&mut server);
    let src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "a/b"))
        .expect(1)
        .create();
    // 器は名前をそのまま載せ、親は宛先フォルダーの id そのもの。
    let root = gd_create_dir(&mut server, "a/b", "PARENT_ID", "200");
    let list_root = gd_children(
        &mut server,
        "10",
        r#"{"id":"21","name":"memo.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"}"#,
    );
    let copy_memo = server
        .mock("POST", "/files/21/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["200"],
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"210","name":"memo.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a/b".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("区切りを含む名前のフォルダーもコピーできること");

    probe.assert();
    src.assert();
    root.assert();
    list_root.assert();
    copy_memo.assert();
}

/// **再現した器の `(実 id, 出所の更新日時)` をジョブ層へ返す**（#1854）。
///
/// 器の実 id を知っているのは `create_dir` を撃った FS 自身だけで、ジョブ層が転送前に採る
/// 相対セグメント列（`transfer_timestamps::collect_source_dir_times`）からは指せない
/// ——`gdrive://{親}/{名前}` は無効な id になる。だから前走査の関門
/// （`dest_addressable_by_path`）は Google Drive では偽で、**そちらの経路は最初から走らない**。
///
/// **`PATCH /files/200` に `.expect(0)` を置くのが要点**——ここで FS が自分で書き戻すと、設定
/// `preserve_dir_timestamps` が OFF でもフォルダーの日時が戻る経路が 1 つだけできる。返すのは
/// 事実だけで、使うかどうかはジョブ層が決める。
///
/// 親（`200`）と子（`201`）に**別々の日時**を持たせるのは、1 つの値を全部の器へ配ってしまう
/// 実装が緑のまま通らないようにするため。並びは**親が先**（`apply_modified` が逆順に適用する）。
#[test]
fn copy_items_partial_reports_the_reproduced_folders_with_their_source_times() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    // 器の日時は FS が自分で書き戻さない（ジョブ層が設定を見て決める）。
    let no_patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/20[01]$".to_string()))
        .expect(0)
        .create();

    let root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let sub = gd_create_dir(&mut server, "sub", "200", "201");
    let _list_root = gd_children(
        &mut server,
        "10",
        &gd_folder_at("22", "sub", "2005-06-07T08:09:10Z"),
    );
    let _list_sub = gd_children(&mut server, "22", "");

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    let (outcome, result) = fs.copy_items_partial(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
        false,
    );
    result.expect("フォルダーのコピーが成功すること");

    assert_eq!(
        outcome.reproduced_dir_times,
        vec![
            // 親が先。`create_dir` が返した実 id（裸 id）で指す。
            (PathBuf::from("200"), gd_time(981_173_106)),
            (PathBuf::from("201"), gd_time(1_118_131_750)),
        ]
    );
    // 実宛先は捕捉できないまま（Undo 対象外）。片方が空でももう片方は返る。
    assert!(outcome.dests.is_empty());
    root.assert();
    sub.assert();
    no_patch.assert();
}

/// **途中で落ちても、作り終えた器のぶんは返す**（#1854 / #1720 と同じ形）。
///
/// 器はもう宛先に在るので、そこまでのぶんは日時を揃えられる。`Result` へ畳むと、部分的に
/// 運べた木のフォルダーだけが転送時刻のまま残る。
#[test]
fn copy_items_partial_keeps_the_folders_it_reproduced_before_failing() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let sub = gd_create_dir(&mut server, "sub", "200", "201");
    let _list_root = gd_children(
        &mut server,
        "10",
        &gd_folder_at("22", "sub", "2005-06-07T08:09:10Z"),
    );
    let _list_sub = gd_children(
        &mut server,
        "22",
        r#"{"id":"31","name":"deep.txt","mimeType":"text/plain","size":"3","modifiedTime":"2003-04-05T06:07:08Z"}"#,
    );
    // 一番深いファイルのコピーだけが落ちる。器 2 つはその前に作り終えている。
    let _copy_deep = server
        .mock("POST", "/files/31/copy")
        .with_status(500)
        .with_body("boom")
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    let (outcome, result) = fs.copy_items_partial(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
        false,
    );

    assert!(result.is_err(), "配下のコピーが落ちたら失敗を返すこと");
    assert_eq!(
        outcome.reproduced_dir_times,
        vec![
            (PathBuf::from("200"), gd_time(981_173_106)),
            (PathBuf::from("201"), gd_time(1_118_131_750)),
        ],
        "落ちる前に作り終えた器は返すこと"
    );
    root.assert();
    sub.assert();
}

/// **進捗は「宛先に作った項目」を数える**（#1844）。
///
/// トップレベル件数は 1 なのに 4 回報告する。`processed_items` を「何件目の項目か」に固定
/// すると、フォルダー 1 個のコピーが最後まで `processed_items == 0` のままになり、**進捗
/// ダイアログが最後まで現れない**——表示の条件は `processed_items > 0 || total_bytes > 0` で、
/// サーバーサイド転送にはバイトが無い（`file_operation_controller` の reveal）。
///
/// `total_items` を超えうるのは、ストリーミング経路（`job_manager::copy_one_item` が配下の
/// ファイルごとに `processed_items` を進める）が既に採っている数え方と同じ。木の総数を先に
/// 知るには配下を丸ごと 1 度余計に列挙するしかない。
///
/// 名前は**今作っている項目のもの**にする（器なら器の名前、配下ならその子の名前）。
#[test]
fn copy_items_reports_progress_for_each_reproduced_item() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let _root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let _sub = gd_create_dir(&mut server, "sub", "200", "201");
    let _list_root = gd_children(
        &mut server,
        "10",
        concat!(
            r#"{"id":"21","name":"memo.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"},"#,
            r#"{"id":"22","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#,
        ),
    );
    let _list_sub = gd_children(
        &mut server,
        "22",
        r#"{"id":"31","name":"deep.txt","mimeType":"text/plain","size":"3","modifiedTime":"2003-04-05T06:07:08Z"}"#,
    );
    let _copy_memo = server
        .mock("POST", "/files/21/copy")
        .with_status(200)
        .with_body(r#"{"id":"210","name":"memo.txt","mimeType":"text/plain"}"#)
        .create();
    let _copy_deep = server
        .mock("POST", "/files/31/copy")
        .with_status(200)
        .with_body(r#"{"id":"310","name":"deep.txt","mimeType":"text/plain"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    let seen: std::sync::Mutex<Vec<(usize, usize, String)>> = std::sync::Mutex::new(Vec::new());
    let record = |info: crate::domain::file_system::ProgressInfo| {
        seen.lock().unwrap().push((
            info.processed_items,
            info.total_items,
            info.current_item_name,
        ));
    };
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        Some(&record),
        None,
    )
    .expect("フォルダーのコピーが成功すること");

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (1, 1, "docs".to_string()),
            (2, 1, "memo.txt".to_string()),
            (3, 1, "sub".to_string()),
            (4, 1, "deep.txt".to_string()),
        ],
    );
}

/// **作った器には更新日時を載せない**（#1835 / #1486）。
///
/// 運んだ**フォルダー**の更新日時は #1486 の `preserve_dir_timestamps` が扱う別の話。設定を
/// 見ずにここで復元すると、設定 OFF でもフォルダーの日時が戻る経路が 1 つだけできる。
/// 出所のメタデータは `modifiedTime` を持っている（`gd_folder` が載せている）ので、素通しで
/// 器の作成本文へ流す実装はここで落ちる。
///
/// **本文は `Matcher::Json`（完全一致）で見る。** `PartialJson` だと余計なフィールドが増えても
/// 気付けない——この Issue より前は「拒まれる `files.copy` の本文に日時が無いこと」を同じ理由で
/// 見張っていた。
#[test]
fn copy_items_creates_the_folder_without_a_modified_time() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let create = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let _list = gd_children(&mut server, "10", "");

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("空フォルダーのコピーが成功すること");

    create.assert();
}

/// **自分の配下へコピーしても止まる**（#1844）。
///
/// アプリの規約では copy を自分の配下へ落とすのは許されている（`evaluate_drop` の self/child
/// 制約は move 限定）。素朴に再帰すると、`sub` を列挙した時点でさっき作った複製が現れて
/// **際限なくフォルダーが増え続ける**——利用者の Drive に無限にゴミを作る形の事故になる。
/// フラット id 系ではパスの包含関係を持てないので、S3 のように入口で弾く形は採れない。
///
/// この一覧は**器の作成で払い出した id をそのまま子として返す**（宛先が出所の配下にあるときに
/// 実際に起こること）。終端条件が消えると、この一覧がもう一度引かれて `expect(1)` が破れる。
#[test]
fn copy_items_does_not_descend_into_a_folder_it_just_created() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let create = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    // 出所を列挙すると、いま作った器（id `200`）が子として現れる。
    let list_src = gd_children(&mut server, "10", &gd_folder("200", "docs"));
    // 作った器の中は覗きに行かない。
    let list_created = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%27200%27.*pageSize=1000".to_string()),
        )
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("自分の配下へのコピーも有限で終わること");

    create.assert();
    list_src.assert();
    list_created.assert();
}

/// **階層の途中でキャンセルできる**（#1844）。
///
/// 深い木のコピーは API 往復が件数ぶん走るので、トップレベルの境界でしか見ないと押した
/// 「キャンセル」が最後まで効かない。トークンは**器を作った直後の進捗通知**で立てる——
/// 「途中で立った」を決定的に再現できる唯一の観測点で、走らせる前に立てると
/// `copy_all` の外側の検査が先に拾ってしまい、再帰の中の検査を素通りする。
///
/// **配下の列挙そのものが走らないこと**まで見る（レビュー P2）。子 1 件ごとの検査だけだと、
/// 全ページを収集し終えてから初めて止まる——Drive の `pageSize` は 1,000 なので、子の多い
/// フォルダーでは継続ページを何本も取った後になり、押したキャンセルが長く無反応になる。
/// `list_all_on` はループの頭で見るので、**1 ページ目を取りに行く前**に返る。
#[test]
fn copy_items_stops_reproducing_a_folder_when_cancelled() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let create = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let list = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%2710%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"files":[{"id":"21","name":"memo.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"}]}"#,
        )
        .expect(0)
        .create();
    let child_copy = server.mock("POST", "/files/21/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let flip = |_: crate::domain::file_system::ProgressInfo| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    };
    let names = vec!["docs".to_string()];
    let result = fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        Some(&flip),
        Some(&cancel),
    );
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "キャンセルが伝わること: {result:?}"
    );

    create.assert();
    list.assert();
    child_copy.assert();
}

/// **複製（`duplicate_item`）も同じ経路を通る**（#1844）。
///
/// `copy_one` にフォルダーが渡る経路は「コピー」「上書きの一時名」「複製」の 3 つで、**動詞で
/// 数えると 2 つに見える**。複製だけ `copy_one` を直に呼んでいると、コピーが直った日に複製だけ
/// 403 で落ちたままになる。
#[test]
fn duplicate_item_reproduces_a_folder() {
    let mut server = Server::new();
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let folder_copy = server.mock("POST", "/files/10/copy").expect(0).create();
    let create = gd_create_dir(&mut server, "docs~1", "PARENT_ID", "200");
    let list = gd_children(&mut server, "10", "");

    let fs = create_test_fs(&server.url());
    fs.duplicate_item(
        &PathBuf::from("gdrive://10"),
        Path::new("PARENT_ID"),
        "docs~1",
        None,
        None,
    )
    .1
    .expect("フォルダーの複製が成功すること");

    folder_copy.assert();
    create.assert();
    list.assert();
}

/// 中止の旗を**先に立てて**フォルダー複製を呼ぶと、器（`create_dir`）は作られるが配下の列挙
/// （`list_all_on`）はページ境界の入口で止まる（#2066 PR#2067 レビュー P1）。
///
/// 合成パス `gdrive://PARENT_ID/docs~1` は `exists` で解決できない（Google Drive はフラット
/// id で、`resolve_existing` の doc が明記する）ので、戻り値 `.0` が**器の実 id**を運ぶことが
/// Undo 履歴の唯一の材料になる。
#[test]
fn duplicate_item_returns_the_partial_container_when_cancelled_mid_tree() {
    let mut server = Server::new();
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    let folder_copy = server.mock("POST", "/files/10/copy").expect(0).create();
    let create = gd_create_dir(&mut server, "docs~1", "PARENT_ID", "200");
    // 器を作った直後の `list_all_on` はループへ入る前にキャンセルを見るので、1 ページ目すら
    // 取りに行かない（列挙 0 回。上の `duplicate_item_reproduces_a_folder` は同じ URL で
    // `expect(1)` を取る）。
    let list = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%2710%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let (made, res) = fs.duplicate_item(
        &PathBuf::from("gdrive://10"),
        Path::new("PARENT_ID"),
        "docs~1",
        None,
        Some(&cancel),
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "キャンセルで返ること: {res:?}"
    );
    assert_eq!(
        made,
        Some(PathBuf::from("200")),
        "器の実 id が部分生成物として返ること"
    );

    folder_copy.assert();
    create.assert();
    list.assert();
}

/// **上書きの一時名もそのまま器の名前になる**（#1153 / #1844）。
///
/// 宛先に同名の**ファイル**が居るフォルダーのコピー（フォルダー同士の上書きは
/// `OverwriteUnsupported` で手前で止まる）。一時名で器を作り、転送が済んでから既存を消して
/// 目的の名前へ改名する——**消すのは転送が成功してから**という規約は階層再現でも同じ。
///
/// 最後の改名には**日時を載せない**。フォルダーの更新日時は #1486 の担当で、ここで載せると
/// 「宛先に同名が有るかどうかでフォルダーの日時が変わる」経路ができる。
#[test]
fn copy_items_overwrite_reproduces_the_folder_under_the_temporary_name() {
    let mut server = Server::new();
    // 宛先に同名のファイル（id `9`）が居る。
    let _probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*name%20%3D%20%27docs%27.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"docs","mimeType":"text/plain","size":"2"}]}"#)
        .expect_at_least(1)
        .create();
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    // 一時名の空き判定（宛先フォルダーの列挙）。
    let _taken = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%27PARENT_ID%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"9","name":"docs","mimeType":"text/plain","size":"2"}]}"#)
        .create();
    let create = gd_create_dir(&mut server, "docs.nextfiler-replacing", "PARENT_ID", "200");
    let _list = gd_children(&mut server, "10", "");
    // 後始末: 一時名で置けた実体を引き直す → 既存を消す → 目的の名前へ改名。
    let placed = server
        .mock(
            "GET",
            Matcher::Regex(
                r"^/files\?q=.*name%20%3D%20%27docs.nextfiler-replacing%27.*pageSize=1$"
                    .to_string(),
            ),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"files":[{}]}}"#,
            gd_folder("200", "docs.nextfiler-replacing")
        ))
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/9").expect(1).create();
    let rename = server
        .mock("PATCH", Matcher::Regex(r"^/files/200$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({ "name": "docs" })))
        .with_status(200)
        .with_body(gd_folder("200", "docs"))
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["docs".to_string()];
    let seen: std::sync::Mutex<Vec<(usize, String)>> = std::sync::Mutex::new(Vec::new());
    let record = |info: crate::domain::file_system::ProgressInfo| {
        seen.lock()
            .unwrap()
            .push((info.processed_items, info.current_item_name));
    };
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        Some(&record),
        None,
    )
    .expect("上書きコピーが成功すること");

    create.assert();
    placed.assert();
    delete.assert();
    rename.assert();
    // **進捗には一時名を出さない。** 転送に使う綴りをそのまま表示すると、利用者には
    // 見覚えの無い `docs.nextfiler-replacing` が進捗ダイアログに出る。
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(1, "docs".to_string())],
        "進捗には目的の名前が出ること"
    );
}

/// 複製（`duplicate_item`）もコピーと同じく新しいオブジェクトを作るので、出所の更新日時を
/// 引き継ぐ（#1835）。
///
/// ローカルの複製はシェル転送が日時を保つため、揃えないと同じ「複製」が FS によって割れる。
#[test]
fn duplicate_item_carries_the_source_modified_time() {
    let mut server = Server::new();
    let src = gd_source_metadata(&mut server).expect(1);
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parents": ["PARENT_ID"],
            "name": "a~1.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a~1.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.duplicate_item(
        &PathBuf::from("gdrive://10"),
        Path::new("PARENT_ID"),
        "a~1.txt",
        None,
        None,
    )
    .1
    .expect("duplicate should succeed");

    src.assert();
    copy.assert();
}

/// **F2 のリネームで更新日時を進めない**（#1845）。
///
/// ローカル・SFTP・FTP・WebDAV の改名は更新日時を変えないのに、Drive の `PATCH {name}` は
/// `modifiedTime` を現在時刻へ進める（実測 2026-08-23）。**同じ F2 の結果が FS によって割れる**
/// ので、改名の前の値を引いて同じ PATCH へ載せる。往復は GET 1 本ぶんだけ増える。
#[test]
fn rename_keeps_the_modified_time() {
    let mut server = Server::new();
    let metadata = gd_source_metadata(&mut server).expect(1);
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/10$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "renamed.txt",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"10","name":"renamed.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("gdrive://10"), "renamed.txt", None)
        .expect("rename should succeed");

    metadata.assert();
    patch.assert();
}

/// **フォルダーのリネームでも更新日時を進めない**（#1845）。
///
/// 転送側（`copy_one` / `move_one`）がフォルダーを外すのは、サーバーサイド転送では宛先の実 id を
/// 持てないから。改名は既存の実体をそのまま指すのでその制約が無く、実測でもフォルダーの
/// `PATCH {name}` は同じく日時を進め、`modifiedTime` を足せば保たれた（2026-08-23）。
/// **転送の「フォルダーは対象外」をそのまま流用すると、この経路だけ直らない。**
#[test]
fn rename_keeps_the_modified_time_of_a_folder() {
    let mut server = Server::new();
    let metadata = server
        .mock("GET", Matcher::Regex(r"^/files/11\?fields=".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"11","name":"docs","mimeType":"application/vnd.google-apps.folder","modifiedTime":"2001-02-03T04:05:06Z"}"#,
        )
        .expect(1)
        .create();
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/11$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "renamed",
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(
            r#"{"id":"11","name":"renamed","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("gdrive://11"), "renamed", None)
        .expect("rename should succeed for a folder");

    metadata.assert();
    patch.assert();
}

/// **秒未満まで保つ**（#1845 レビュー P2）。
///
/// Drive の `modifiedTime` はミリ秒を持ち（実測 2026-08-23: `2026-08-23T13:11:02.210Z`）、
/// 読み取り側は `timestamp_subsec_nanos()` を `SystemTime` へ入れている。書き戻す側で 0 に
/// 潰すと、**改名は日時を変えないという契約そのもの**が秒未満を削る——1 回の F2 で
/// `...06.210Z` が `...06Z` になり、日時を厳密に比較するバックアップ / 同期に差分が出る。
///
/// フィクスチャの小数部は**丸めでは復元できない値**にしてある。`.500Z` のような値だと
/// 切り捨て / 四捨五入の取り違えが偶然一致しうる。
#[test]
fn rename_keeps_the_sub_second_part_of_the_modified_time() {
    let mut server = Server::new();
    let metadata = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"10","name":"a.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06.210Z"}"#,
        )
        .expect(1)
        .create();
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/10$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "name": "renamed.txt",
            "modifiedTime": "2001-02-03T04:05:06.210+00:00",
        })))
        .with_status(200)
        .with_body(r#"{"id":"10","name":"renamed.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("gdrive://10"), "renamed.txt", None)
        .expect("rename should succeed");

    metadata.assert();
    patch.assert();
}

/// 現在の更新日時が読めなくても**改名そのものは通す**（#1845）。
///
/// 日時を揃えられないことを理由に「名前を変えられません」を出すのは筋が違う。同時に、
/// **現在時刻で埋めない**——埋めると日時が揃っているように見えて改名時刻を書いただけになる。
#[test]
fn rename_still_succeeds_when_the_modified_time_is_unreadable() {
    let mut server = Server::new();
    let metadata = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"message":"boom"}}"#)
        .expect(1)
        .create();
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/10$".to_string()))
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed.txt" })))
        .with_status(200)
        .with_body(r#"{"id":"10","name":"renamed.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("gdrive://10"), "renamed.txt", None)
        .expect("rename should succeed without the current timestamp");

    metadata.assert();
    patch.assert();
}

/// **同じフォルダーへの移動でコピー元を消さない**（#1153）。
///
/// フラット id 系は `src.parent()` を導けないため UI 側の no-op ガードが素通りする。宛先に
/// 見つかる同名項目は移動元自身なので、上書きを選ばれても削除に進んではいけない。Google Drive の
/// 削除は完全削除（`DELETE`）でも trash 送り（`PATCH`）でも、進むと利用者の実体を失わせる。
#[test]
fn move_items_into_same_folder_never_deletes_the_source() {
    let mut server = Server::new();
    // name フィルター検索が移動元自身（id 10）を返す＝同じフォルダーへの移動。
    let _probe = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"10","name":"a.txt","mimeType":"text/plain","size":"9"}]}"#)
        .create();
    let delete = server.mock("DELETE", "/files/10").expect(0).create();
    let patch = server
        .mock("PATCH", Matcher::Regex(r"^/files/10".to_string()))
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    // 「上書き」を選ぶ delegate でも消してはいけない。
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("same-folder move should be a silent no-op");

    delete.assert();
    patch.assert();
    assert!(!conflict.overwrote());
}

// ─── サーバーサイド検索（#1301）──────────────────────────────────────────

/// **Google Drive はサーバーサイド検索を引き受けない**（`search://` は再帰走査のまま）。
///
/// 実測で 2 つが確定している:
///
/// 1. `q` にサブツリーを限定する書き方が無い（`'{id}' in parents` は直下のみ）。
/// 2. **ルート起点でも基底の外へ広がる**。`files.list` の既定 `user` corpus はマイドライブに
///    無い共有アイテム（Shared with me）も含み、通常の列挙・再帰走査（`'root' in parents`）と
///    範囲が食い違う。絞り込みは `sharedWithMe = false` が 400、`'me' in owners` は
///    マイドライブ配下と厳密に一致しない。
///
/// 一度「ルート起点だけ引き受ける」実装を入れて共有ファイルが結果に出たので、**宣言が
/// 戻っていないこと**を固定する。ここが真になると、速いが基底の外を返す検索に逆戻りする。
#[test]
fn search_capability_is_never_declared() {
    let fs = create_test_fs("https://www.googleapis.com/drive/v3");
    for base in ["root", "gdrive://root", "workid", "gdrive://workid"] {
        for query in [
            SearchQuery::new("report"),
            SearchQuery::parse_omnibar_text("content:needle"),
            SearchQuery::parse_omnibar_text("report type:image"),
        ] {
            assert!(
                !fs.supports_search(Path::new(base), &query),
                "base={base} query={query:?} は引き受けないべき"
            );
        }
    }
}

/// `q` の文字列リテラルはバックスラッシュを先に退避してからクォートを処理する。
/// 順序が逆だと、クォート用に足したバックスラッシュ自身がもう一度エスケープされて
/// `\\'` になり、リテラルが閉じてクエリが壊れる。
///
/// 検索は引き受けなくなったが、この関数は一覧（`'{id}' in parents`）が使い続ける。
#[test]
fn drive_literals_escape_backslashes_before_quotes() {
    use provider::escape_drive_literal;
    assert_eq!(escape_drive_literal("it's"), r"it\'s");
    assert_eq!(escape_drive_literal(r"a\b"), r"a\\b");
    // 両方入っている場合が本番。`a\'b` になれば正しく、`a\\'b` ならリテラルが閉じる。
    assert_eq!(escape_drive_literal(r"a\'b"), r"a\\\'b");
}

// ─── ショートカット（#1869）────────────────────────────────────────────────────
//
// Drive のショートカット（`application/vnd.google-apps.shortcut`）は**本体バイトも子も
// 持たない**項目で、`shortcutDetails` が参照先を指す。同一性はショートカット自身に残す
// （改名・削除・移動はショートカットに効く）まま、**種別と通行だけ**参照先へ寄せる。
//
// ここの JSON はモックが返す綴りなので、**実 API がこの形で返すことの根拠にはならない**
// （#1778）。実アカウントでの確認は Issue の実機検証で行う。

/// ショートカットの JSON 本文。`target_mime` が `None` なら**参照先が辿れない**
/// （削除済み／権限が無い）ときの形——Drive はフィールドごと落とす。
fn gd_shortcut(id: &str, name: &str, target_id: &str, target_mime: Option<&str>) -> String {
    let mime = match target_mime {
        Some(m) => format!(r#","targetMimeType":"{m}""#),
        None => String::new(),
    };
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.shortcut",
            "shortcutDetails":{{"targetId":"{target_id}"{mime}}}}}"#
    )
}

/// ショートカットかどうかを確かめる 1 往復（`files.get`）。`body` を返す。
///
/// **`fields` に `shortcutDetails` を要求していることまで URL で縛る。** モックは自分が
/// 書いた JSON を返すので、要求していなくても本文には参照先が載る——綴りを落とす変異が
/// 応答の側だけを見るテストでは素通りする（#1778）。
fn gd_shortcut_probe(server: &mut Server, id: &str, body: &str) -> mockito::Mock {
    server
        .mock(
            "GET",
            Matcher::Regex(format!(r"^/files/{id}\?fields=.*shortcutDetails")),
        )
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(body)
        .expect(1)
        .create()
}

/// **フォルダーへのショートカットはフォルダーとして並ぶ**（#1869）。
///
/// 種別は `mimeType`（＝`…apps.shortcut`）ではなく `shortcutDetails.targetMimeType` で決まる。
/// これが直らないと、一覧でファイルに見えて開いても降りられない。
#[tokio::test]
async fn list_page_types_a_folder_shortcut_as_a_directory() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27root%27".to_string()))
        .with_status(200)
        .with_body(format!(
            r#"{{"files":[{}]}}"#,
            gd_shortcut(
                "SC1",
                "docs へのショートカット",
                "T1",
                Some("application/vnd.google-apps.folder")
            )
        ))
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].file_type, FileType::Directory);
    // **同一性はショートカット自身**——改名・削除・移動が参照先へ効いてしまうと、
    // ショートカットを消したつもりで本体が消える。
    assert_eq!(items[0].path, PathBuf::from("gdrive://SC1"));
}

/// ファイルへのショートカットはファイルのまま。種別を参照先から採ることが
/// 「何でもフォルダーにする」ではないことを、フォルダー側と対で縛る。
#[tokio::test]
async fn list_page_types_a_file_shortcut_as_a_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27root%27".to_string()))
        .with_status(200)
        .with_body(format!(
            r#"{{"files":[{}]}}"#,
            gd_shortcut(
                "SC2",
                "memo.txt へのショートカット",
                "T2",
                Some("text/plain")
            )
        ))
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items[0].file_type, FileType::File);
    assert_eq!(items[0].path, PathBuf::from("gdrive://SC2"));
}

/// **参照先が辿れないショートカットはファイルとして並ぶ**（#1869）。
///
/// 削除済み・権限が無いと `targetMimeType` はフィールドごと落ちるので、種別は自分の mime
/// （＝ショートカット）へ戻る。ここでフォルダーに倒すと、開いて空のフォルダーが出る——
/// 「壊れたリンク」ではなく「空のフォルダー」に見えるぶん、症状としては悪化する。
#[tokio::test]
async fn list_page_types_a_broken_shortcut_as_a_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27root%27".to_string()))
        .with_status(200)
        .with_body(format!(
            r#"{{"files":[{}]}}"#,
            gd_shortcut("SC3", "消えた先", "GONE", None)
        ))
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items[0].file_type, FileType::File);
}

/// **フォルダーへのショートカットの下へ降りると参照先の子が並ぶ**（#1869）。
///
/// ショートカットの id を親にした `q` は 200 + 空リストを返す（エラーにならない）ので、
/// 空だったときだけ 1 回引いて確かめ、ショートカットなら参照先で引き直す。
/// **参照先の列挙に `.expect(1)` を置くのが要点**——引き直しをしない実装は
/// 「空のフォルダー」を返して素通りしてしまう。
#[tokio::test]
async fn list_page_follows_a_folder_shortcut_to_its_target() {
    let mut server = Server::new_async().await;
    let empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27SC1%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect(1)
        .create_async()
        .await;
    let probe = gd_shortcut_probe(
        &mut server,
        "SC1",
        &gd_shortcut(
            "SC1",
            "docs へのショートカット",
            "T1",
            Some("application/vnd.google-apps.folder"),
        ),
    );
    let target = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27T1%27".to_string()))
        .with_status(200)
        .with_body(
            r#"{"files":[{"id":"31","name":"deep.txt","mimeType":"text/plain","size":"3"}]}"#,
        )
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("gdrive://SC1"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "deep.txt");
    assert_eq!(next, None);
    empty.assert_async().await;
    probe.assert_async().await;
    target.assert_async().await;
}

/// 本当に空のフォルダーは、確かめの 1 往復を払ったうえで**空のまま**返る。
///
/// 引き直しの列挙に `.expect(0)` を置く——ショートカットでない親まで引き直す実装は、
/// 上の `list_page_follows_a_folder_shortcut_to_its_target` だけでは緑になる。
#[tokio::test]
async fn list_page_keeps_an_empty_folder_empty() {
    let mut server = Server::new_async().await;
    let empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27EMPTY%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect(1)
        .create_async()
        .await;
    let probe = gd_shortcut_probe(
        &mut server,
        "EMPTY",
        r#"{"id":"EMPTY","name":"empty","mimeType":"application/vnd.google-apps.folder"}"#,
    );
    // 別の親で引き直す実装は、モックに無い URL を撃って 501 になり `Err` で落ちる。
    // 同じ親で引き直す実装は、下の `empty.assert()`（`expect(1)`）が捕まえる。

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("gdrive://EMPTY"), None)
        .await
        .expect("list_page should succeed");

    assert!(items.is_empty());
    empty.assert_async().await;
    probe.assert_async().await;
}

/// **中身のあるフォルダーでは往復が 1 つも増えない**（#1869）。
///
/// 確かめを無条件に撃つ実装——「先にショートカットか引く」形——は、通常の一覧すべてに
/// 1 往復を足す。`.expect(0)` はその形を落とすためにある。
#[tokio::test]
async fn list_page_does_not_probe_when_the_folder_has_children() {
    let mut server = Server::new_async().await;
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27root%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[{"id":"1","name":"a","mimeType":"text/plain"}]}"#)
        .create_async()
        .await;
    let probe = server
        .mock("GET", Matcher::Regex(r"^/files/root\?fields=".to_string()))
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    probe.assert_async().await;
}

/// 継続ページ（`cursor` が在る）が空でも確かめない（#1869）。
///
/// 継続トークンが返っている時点で 1 ページ目は空でなかった＝ショートカットではないと
/// 確定している。ここを見落とすと、**ページングの最後の 1 往復ごとに**確かめが増える。
#[tokio::test]
async fn list_page_does_not_probe_on_a_continuation_page() {
    let mut server = Server::new_async().await;
    let _listing = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*pageToken=P2".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create_async()
        .await;
    let probe = server
        .mock("GET", Matcher::Regex(r"^/files/SC1\?fields=".to_string()))
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(
            &http!(client, url),
            Path::new("gdrive://SC1"),
            Some("P2".to_string()),
        )
        .await
        .expect("list_page should succeed");

    assert!(items.is_empty());
    probe.assert_async().await;
}

/// **ファイルへのショートカットは参照先の本体を読む**（#1869）。
///
/// ショートカットの id への `alt=media` は本体を持たないので失敗する。失敗したときだけ
/// 参照先を引いて 1 度だけ引き直す。
#[test]
fn open_read_falls_back_to_the_shortcut_target() {
    use std::io::Read;

    let mut server = Server::new();
    let failed = server
        .mock("GET", Matcher::Regex(r"^/files/SC2\?alt=media".to_string()))
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"message":"fileNotDownloadable"}}"#)
        .expect(1)
        .create();
    let probe = gd_shortcut_probe(
        &mut server,
        "SC2",
        &gd_shortcut(
            "SC2",
            "memo.txt へのショートカット",
            "T2",
            Some("text/plain"),
        ),
    );
    let target = server
        .mock("GET", Matcher::Regex(r"^/files/T2\?alt=media".to_string()))
        .with_status(200)
        .with_body("hello target")
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("gdrive://SC2"))
        .expect("open_read should follow the shortcut");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello target");
    failed.assert();
    probe.assert();
    target.assert();
}

/// ショートカットでなければ**最初の失敗をそのまま返す**（#1869）。
///
/// 参照先を引けなかったことを理由に別のエラーへすり替えると、ふつうのファイルが読めない
/// ときの診断が消える。
#[test]
fn open_read_keeps_the_original_error_for_a_plain_file() {
    let mut server = Server::new();
    let _failed = server
        .mock("GET", Matcher::Regex(r"^/files/X9\?alt=media".to_string()))
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"message":"insufficientPermissions"}}"#)
        .create();
    let _probe = gd_shortcut_probe(
        &mut server,
        "X9",
        r#"{"id":"X9","name":"a.txt","mimeType":"text/plain"}"#,
    );

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    // `Box<dyn Read + Send>` は `Debug` を持たないので `expect_err` は使えない。
    let Err(err) = provider.open_read(&http!(client, url), Path::new("gdrive://X9")) else {
        panic!("a plain unreadable file should stay an error");
    };

    match err {
        AppError::GoogleDriveError(msg) => {
            assert!(
                msg.contains("insufficientPermissions"),
                "最初の失敗が残っていない: {msg}"
            );
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// **読めたファイルでは確かめを撃たない**（#1869）。往復ゼロを `.expect(0)` で固定する。
#[test]
fn open_read_does_not_probe_on_success() {
    use std::io::Read;

    let mut server = Server::new();
    let _ok = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?alt=media".to_string()))
        .with_status(200)
        .with_body("hello drive")
        .create();
    let probe = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?fields=".to_string()))
        .expect(0)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("gdrive://ABC"))
        .expect("open_read should succeed");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello drive");
    probe.assert();
}

/// **自分自身を指す応答では引き直さない**（#1869）。
///
/// Drive がこう返すことは無いはずだが、通すと同じ id で引き直して同じ空のページを得る
/// ——1 往復ぶん無駄になる。列挙の `.expect(1)` がその往復を数えている。
#[tokio::test]
async fn list_page_ignores_a_self_referential_shortcut() {
    let mut server = Server::new_async().await;
    let empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27SELF%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .expect(1)
        .create_async()
        .await;
    let _probe = gd_shortcut_probe(
        &mut server,
        "SELF",
        &gd_shortcut(
            "SELF",
            "自分",
            "SELF",
            Some("application/vnd.google-apps.folder"),
        ),
    );

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("gdrive://SELF"), None)
        .await
        .expect("list_page should succeed");

    assert!(items.is_empty());
    empty.assert_async().await;
}

/// **フォルダーの中の「そのフォルダーへのショートカット」でコピーが止まる**（#1869）。
///
/// 種別を参照先から採ると、ショートカットは `is_dir()` が真になり階層再現コピーが降りる
/// ——参照先が祖先だと、**Drive に無限にフォルダーを作り続ける**。`ctx.reproduced`
/// （#1844）はこの操作が作った器しか見ないので、**元から在る循環**には 1 件も一致しない。
///
/// 器の作成に `.expect(1)` を置くのが要点——止まらない実装はここが何度も呼ばれる。
/// 循環の入口（ショートカット）ぶんの器は作られたまま残るので、そちらは 1 回。
#[test]
fn copy_items_stops_at_a_shortcut_that_points_back_to_an_ancestor() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .expect(1)
        .create();

    let root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    let loop_dir = gd_create_dir(&mut server, "docs へのショートカット", "200", "201");
    // 出所の中身: 自分自身（id=10）を指すショートカット 1 つ。
    // **2 回引かれる**——1 回目は出所の列挙、2 回目はショートカットの参照先としての列挙。
    let list_root = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%2710%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"files":[{}]}}"#,
            gd_shortcut(
                "SC1",
                "docs へのショートカット",
                "10",
                Some("application/vnd.google-apps.folder")
            )
        ))
        .expect(2)
        .create();
    // ショートカットへ降りると空 → 確かめ → 参照先（＝10）の列挙。同じ中身が返る。
    let _empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27SC1%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    let _shortcut_probe = server
        .mock("GET", Matcher::Regex(r"^/files/SC1\?fields=".to_string()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(gd_shortcut(
            "SC1",
            "docs へのショートカット",
            "10",
            Some("application/vnd.google-apps.folder"),
        ))
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should finish instead of looping forever");

    root.assert();
    loop_dir.assert();
    list_root.assert();
}

/// **ショートカットの下の 2 ページ目も参照先の id で引く**（#1869）。
///
/// `pageToken` は参照先の `q` に紐づくので、継続要求でショートカット自身の id から `q` を
/// 組み直すとトークンと問い合わせが食い違う。参照先の子が `pageSize`（1,000）を超えたときだけ
/// 出るので、1 ページで収まるテストだけでは決して現れない。
///
/// 2 ページ目の列挙に `.expect(1)`、確かめ（`files.get`）に `.expect(1)` を置く——継続で
/// もう一度確かめる実装は往復が増え、ショートカット id で組む実装はこのモックに当たらず
/// 501 で落ちる。
#[tokio::test]
async fn list_page_pages_through_a_shortcut_target() {
    let mut server = Server::new_async().await;
    let _empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27SC1%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create_async()
        .await;
    let probe = gd_shortcut_probe(
        &mut server,
        "SC1",
        &gd_shortcut(
            "SC1",
            "docs へのショートカット",
            "T1",
            Some("application/vnd.google-apps.folder"),
        ),
    );
    let page1 = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%27T1%27.*orderBy=folder,name$".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"nextPageToken":"P2","files":[{"id":"1","name":"a","mimeType":"text/plain"}]}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let page2 = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%27T1%27.*pageToken=P2".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"2","name":"b","mimeType":"text/plain"}]}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (first, cursor) = provider
        .list_page(&http!(client, url), Path::new("gdrive://SC1"), None)
        .await
        .expect("first page should succeed");
    assert_eq!(first[0].name, "a");
    let cursor = cursor.expect("参照先に続きが在るのでカーソルが返るべき");

    // 共通層は**同じ親パス**（ショートカット）とカーソルで呼び直す。
    let (second, next) = provider
        .list_page(&http!(client, url), Path::new("gdrive://SC1"), Some(cursor))
        .await
        .expect("second page should succeed");

    assert_eq!(second.len(), 1);
    assert_eq!(second[0].name, "b");
    assert_eq!(next, None);
    probe.assert_async().await;
    page1.assert_async().await;
    page2.assert_async().await;
}

/// **循環ガードは兄弟の枝を飛ばさない**（#1869）。
///
/// 控えを「この操作で一度でも降りた場所」にすると、A の下に Z（さらに下に Y）と Z への
/// ショートカットが在るとき、ショートカット側を降りた時点で Y が既に載っていて**中身が
/// 丸ごと欠ける**——しかも飛ばした結果はエラーにならないので静かに消える。
///
/// Y の器の作成に `.expect(2)`（Z' の下と SC' の下）を置くのが要点。
#[test]
fn copy_items_reproduces_a_shortcut_target_that_was_already_copied() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .expect(1)
        .create();

    let _root = gd_create_dir(&mut server, "docs", "PARENT_ID", "200");
    // A の下: Z（id=20）と Z を指すショートカット（id=SC1）。
    let _list_root = gd_children(
        &mut server,
        "10",
        &format!(
            r#"{{"id":"20","name":"Z","mimeType":"application/vnd.google-apps.folder"}},{}"#,
            gd_shortcut(
                "SC1",
                "Z へのショートカット",
                "20",
                Some("application/vnd.google-apps.folder")
            )
        ),
    );
    // Z の中身: Y（id=30）。Z 経由とショートカット経由で **2 回** 引かれる。
    let _list_z = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%2720%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"files":[{"id":"30","name":"Y","mimeType":"application/vnd.google-apps.folder"}]}"#,
        )
        .expect(2)
        .create();
    let _list_y = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=%2730%27.*pageSize=1000".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    // Y は空なので確かめが走る（ショートカットではない）。
    let _y_probe = server
        .mock("GET", Matcher::Regex(r"^/files/30\?fields=".to_string()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"30","name":"Y","mimeType":"application/vnd.google-apps.folder"}"#)
        .create();
    let _sc_empty = server
        .mock("GET", Matcher::Regex(r"^/files\?q=%27SC1%27".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    let _sc_probe = server
        .mock("GET", Matcher::Regex(r"^/files/SC1\?fields=".to_string()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(gd_shortcut(
            "SC1",
            "Z へのショートカット",
            "20",
            Some("application/vnd.google-apps.folder"),
        ))
        .create();

    let _z_dir = gd_create_dir(&mut server, "Z", "200", "201");
    let _sc_dir = gd_create_dir(&mut server, "Z へのショートカット", "200", "202");
    // **Y の器は 2 つできる**——Z' の下（201）と SC' の下（202）。
    let y_dirs = server
        .mock("POST", "/files")
        .match_body(Matcher::PartialJson(serde_json::json!({ "name": "Y" })))
        .with_status(200)
        .with_body(gd_folder("300", "Y"))
        .expect(2)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    y_dirs.assert();
}

// ─── ネイティブ形式の書き出し（#1874）──────────────────────────────────────────

/// `export` のモック。**`mimeType` を URL で縛る**——モックは自分が書いた本文を返すので、
/// 要求した形式を見ないテストでは「docx を頼んだのに pptx が返る」変異が素通りする。
fn gd_export(server: &mut Server, id: &str, mime: &str, body: &str) -> mockito::Mock {
    server
        .mock(
            "GET",
            Matcher::Regex(format!(
                r"^/files/{id}/export\?mimeType={}$",
                regex_lite_escape(&urlencoding::encode(mime))
            )),
        )
        .with_status(200)
        .with_body(body)
        .expect(1)
        .create()
}

/// 正規表現で特別扱いされる文字（`mimeType` の綴りに現れるのは `.` `+` `-`）を落とす。
fn regex_lite_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let esc = matches!(c, '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '$' | '^');
            esc.then_some('\\').into_iter().chain(std::iter::once(c))
        })
        .collect()
}

/// **書き出しは種別ごとの形式で撃ち、実バイト数を名乗る**（#1874）。
///
/// **FS が持つセルの現在値が計画に効く**（#1885）。
///
/// 設計の要はここ——構築時に受け取った [`ExportFormatCell`] を FS が持ち続け、`export_plan` が
/// **呼ばれるたびに読む**からこそ、コピーと外部 D&D の 2 経路が設定変更へ同時に追随する。
/// 構築時の値を写して固める実装だと、起動直後は正しく見えるのに設定変更が永久に届かない。
///
/// 名前と `mimeType` の**両方**を見る。片方だけだと、拡張子は `.pdf` なのに docx を撃つ
/// （またはその逆の）実装が素通りする。往復は無い（`export_plan` は純粋な写像）。
#[test]
fn the_export_plan_reads_the_current_value_of_the_shared_cell() {
    use crate::domain::file_system::ExportableFileSystem;
    use crate::domain::google_export::{DocumentFormat, ExportFormatCell};
    use crate::infrastructure::google_drive_filesystem::google_drive_filesystem;

    let cell = ExportFormatCell::default();
    let fs = google_drive_filesystem(
        auth_service_with_token("dummy_token", ServiceType::GoogleDrive),
        cell.clone(),
    );
    let subkind = Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document));

    let plan = fs.export_plan("メモ", subkind).expect("計画が立つこと");
    assert_eq!(plan.file_name, "メモ.docx", "既定は #1874 の固定値");

    cell.set(GoogleExportFormats {
        document: DocumentFormat::Pdf,
        ..GoogleExportFormats::default()
    });

    let plan = fs.export_plan("メモ", subkind).expect("計画が立つこと");
    assert_eq!(plan.file_name, "メモ.pdf", "生きている FS へ変更が届くこと");
    assert_eq!(plan.mime_type, "application/pdf", "撃つ形式も変わること");
}

/// 6 種別を 1 本で覆うのは、`mimeType` の綴りと拡張子が同じ表（`domain::google_export`）から
/// 出ていることを、**FS 境界を通した形**でも押さえるため。純関数側のテストは表そのものを
/// 見ているが、URL の組み立てで綴りを落とす変異はそちらでは捕まらない。
///
/// **成功経路の往復は 1 本だけ。** ショートカット探索（#1869）も名前の取得（PR#1876）も
/// 「失敗したときだけ」なので、成功したのに撃つ実装は `expect(0)` で落ちる。
#[test]
fn export_requests_the_format_for_each_native_kind_and_reports_its_length() {
    use std::io::Read;

    for (kind, mime) in [
        (
            GoogleNativeKind::Document,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        (
            GoogleNativeKind::Spreadsheet,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        (
            GoogleNativeKind::Presentation,
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        (GoogleNativeKind::Drawing, "image/png"),
        (
            GoogleNativeKind::Script,
            "application/vnd.google-apps.script+json",
        ),
        (GoogleNativeKind::Video, "video/mp4"),
    ] {
        let mut server = Server::new();
        let body = "exported bytes";
        let m = gd_export(&mut server, "DOC", mime, body);
        // 成功したら探索は 1 本も飛ばない。
        let probe = server
            .mock(
                "GET",
                Matcher::Regex(r"^/files/DOC\?fields=.*shortcutDetails".to_string()),
            )
            .expect(0)
            .create();

        let url = server.url();
        let client = client();
        let provider = GoogleDriveProvider::create();
        let plan = kind.plan("メモ", GoogleExportFormats::default());
        let (mut reader, size) = provider
            .open_export(&http!(client, url), Path::new("gdrive://DOC"), &plan)
            .unwrap_or_else(|e| panic!("{kind:?} の export は成功するはず: {e:?}"));

        let mut buf = String::new();
        reader
            .read_to_string(&mut buf)
            .expect("read should succeed");
        assert_eq!(buf, body, "{kind:?} の本体");
        assert_eq!(
            size,
            Some(body.len() as u64),
            "{kind:?}: 応答が名乗った実バイト数を返すこと（一覧の size ではない）"
        );
        m.assert();
        probe.assert();
    }
}

/// **`Content-Length` が無ければ `None`。** 推測した値で埋めない（#1874）。
///
/// チャンク転送で返る形式があっても、呼び出し側は「総量不明」として運べる
/// （進捗はバイトを持たない通知になり、アップロードは終端を `is_last` で確定する）。
/// ここを一覧の `size` で埋めると、Drive のネイティブ形式では約 119 倍ずれた分母になる。
#[test]
fn export_without_a_content_length_reports_an_unknown_size() {
    use std::io::Read;

    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/DOC/export\?mimeType=".to_string()),
        )
        .with_status(200)
        .with_chunked_body(|w| w.write_all(b"chunked bytes"))
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let plan = GoogleNativeKind::Document.plan("メモ", GoogleExportFormats::default());
    let (mut reader, size) = provider
        .open_export(&http!(client, url), Path::new("gdrive://DOC"), &plan)
        .expect("チャンク転送でも開けること");

    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");
    assert_eq!(buf, "chunked bytes");
    assert_eq!(size, None, "名乗っていない長さを埋めないこと");
}

/// **10 MB 超えは専用のエラーへ落ちる**（#1874）。
///
/// `fileNotDownloadable`（#1868）と同じ 403 だが、利用者の次の一手が違う——あちらは
/// 「持ち出せない種別」で何度試しても変わらないが、こちらはブラウザーから落とせる。
/// 生 JSON のままにすると、#1868 が閉じた「403 を再ログインで直ると読ませる」穴が開く。
///
/// 名前は失敗したときの 1 往復から採る（成功経路では撃たない）。
#[test]
fn export_over_the_size_limit_is_its_own_error_with_the_item_name() {
    let mut server = Server::new();
    let export = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/BIG/export\?mimeType=".to_string()),
        )
        .with_status(403)
        .with_body(
            r#"{"error":{"code":403,"message":"This file is too large to be exported.","errors":[{"message":"This file is too large to be exported.","domain":"global","reason":"exportSizeLimitExceeded"}]}}"#,
        )
        .expect(1)
        .create();
    let probe = gd_shortcut_probe(
        &mut server,
        "BIG",
        r#"{"id":"BIG","name":"大きな資料","mimeType":"application/vnd.google-apps.document"}"#,
    );

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let plan = GoogleNativeKind::Document.plan("大きな資料", GoogleExportFormats::default());
    let err = provider
        .open_export(&http!(client, url), Path::new("gdrive://BIG"), &plan)
        .err()
        .expect("上限超えは Err になるはず");

    match err {
        AppError::GoogleDriveExportTooLarge(name) => assert_eq!(
            name.as_deref(),
            Some("大きな資料"),
            "どの項目をブラウザーで落とせばよいか分かるよう名前を運ぶこと"
        ),
        other => panic!("expected GoogleDriveExportTooLarge, got {other:?}"),
    }
    export.assert();
    probe.assert();
}

/// **ショートカットは参照先の id で引き直す**（#1874 / #1869 と同じ形）。
///
/// 形式と宛先の名前は既に参照先の種別で決まっている（`effective_mime`）ので、引き直すのは
/// id だけ。引き直さないと、Drive でショートカットを掴んだときだけ書き出しが失敗する。
#[test]
fn export_retries_a_shortcut_with_its_target_id() {
    use std::io::Read;

    let mut server = Server::new();
    let first = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/SHORT/export\?mimeType=".to_string()),
        )
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .expect(1)
        .create();
    let probe = gd_shortcut_probe(
        &mut server,
        "SHORT",
        &gd_shortcut(
            "SHORT",
            "近道",
            "TARGET",
            Some("application/vnd.google-apps.document"),
        ),
    );
    let retry = gd_export(
        &mut server,
        "TARGET",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "target bytes",
    );

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let plan = GoogleNativeKind::Document.plan("近道", GoogleExportFormats::default());
    let (mut reader, size) = provider
        .open_export(&http!(client, url), Path::new("gdrive://SHORT"), &plan)
        .expect("参照先で引き直して開けること");

    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");
    assert_eq!(buf, "target bytes");
    assert_eq!(size, Some("target bytes".len() as u64));
    first.assert();
    probe.assert();
    retry.assert();
}

/// **計画は一覧が運んできた細分種別から出る。往復は 1 本も増えない**（#1874）。
///
/// `gdrive://{id}` は不透明 id で mime を含まないので、ここで `files.get` を撃つ実装だと
/// **変換の対象でない通常のファイル 1 件ごとにも**往復が乗る。サーバーを一切用意せずに
/// 呼べることが、その往復が無いことの証明になっている。
#[test]
fn export_plan_comes_from_the_listing_without_a_round_trip() {
    let provider = GoogleDriveProvider::create();

    let plan = provider
        .export_plan(
            "メモ",
            Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
        )
        .expect("ネイティブ形式には計画が在ること");
    assert_eq!(plan.file_name, "メモ.docx");
    assert_eq!(
        plan.mime_type,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );

    assert!(
        provider.export_plan("photo.jpg", None).is_none(),
        "通常のファイルはそのまま運ぶ（計画を持たない）"
    );
    assert!(
        provider
            .export_plan("bookmark", Some(ItemSubkind::Bookmark))
            .is_none(),
        "Drive に在り得ない細分種別で変換へ倒れないこと"
    );
}

/// **一覧はネイティブ形式に細分種別を載せ、それ以外には載せない**（#1874）。
///
/// これが落ちると計画が立たず、`open_read` の #1868 の診断で止まったままになる（＝利用者から
/// 見て「直っていない」）。逆に通常のファイルへ載ると、運べていたものが `export` へ振られる。
///
/// **ショートカットは参照先の種別**（`effective_mime`）。参照先が Google スプレッドシートなら
/// 書き出す形式も宛先の名前もそれで決まる。
#[tokio::test]
async fn list_page_marks_only_exportable_native_items_with_a_subkind() {
    let mut server = Server::new_async().await;
    let shortcut = gd_shortcut(
        "SC",
        "近道",
        "TARGET",
        Some("application/vnd.google-apps.spreadsheet"),
    );
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files\?q=".to_string()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{"files":[
                {{"id":"1","name":"メモ","mimeType":"application/vnd.google-apps.document"}},
                {{"id":"2","name":"アンケート","mimeType":"application/vnd.google-apps.form"}},
                {{"id":"3","name":"写真.jpg","mimeType":"image/jpeg"}},
                {{"id":"4","name":"フォルダー","mimeType":"application/vnd.google-apps.folder"}},
                {shortcut}
            ]}}"#
        ))
        .create();

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    let (items, _) = provider
        .list_page(&http!(client, url), Path::new("root"), None)
        .await
        .expect("list should succeed");

    let subkinds: Vec<_> = items.iter().map(|i| (i.name.as_str(), i.subkind)).collect();
    assert_eq!(
        subkinds,
        vec![
            (
                "メモ",
                Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document))
            ),
            // 書き出せないネイティブ形式は #1868 の診断のまま（あの実装は生きている）。
            ("アンケート", None),
            ("写真.jpg", None),
            ("フォルダー", None),
            (
                "近道",
                Some(ItemSubkind::GoogleNative(GoogleNativeKind::Spreadsheet))
            ),
        ]
    );
}

/// 同名でも別の新しい id の実体を作り、既存は変えない（実測 2026-10-13）ので、契約の (b) の側として
/// 排他的作成を宣言する（#2627）。
#[test]
fn google_drive_declares_exclusive_create() {
    assert!(GoogleDriveProvider::create().supports_exclusive_create());
}
