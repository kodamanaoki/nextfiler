use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileSystem, FileType, ItemSubkind, SearchableFileSystem, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::google_export::{GoogleAppKind, GoogleExportFormats, GoogleNativeKind};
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

// ─── Common helpers ───────────────────────────────────────────────────────────

/// The HTTP client for provider-level tests.
fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// A macro for building the `CloudHttp` for provider-level tests by borrowing.
/// `token` is a dummy (no `AuthService` is needed, and the mock server does not verify the token).
macro_rules! http {
    ($client:expr, $url:expr) => {
        CloudHttp {
            client: &$client,
            upload_client: &$client,
            transfer_client: &$client,
            base_url: &$url,
            token: "dummy_token",
        }
    };
}

/// Builds a [`GoogleDriveFileSystem`] with the mock server URL injected, for FS-level tests
/// (`resolve_existing` / `resolve_virtual_path` / the count loop / collision resolution).
fn create_test_fs(url: &str) -> GoogleDriveFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::GoogleDrive);
    GoogleDriveFileSystem::new(auth_service).with_base_url(url)
}

// ─── Common contract (the same shape as Box) ──────────────────────────────────

/// The case description for running Google Drive through the contract harness of
/// [`rest_cloud_test_support`].
///
/// The verification lives on the harness side, and only the URLs and the JSON spelling of Google
/// Drive are placed here (for the point that size is returned as a JSON string too, this body
/// serves directly as the verification of the deserializer).
fn contract_case() -> RestCloudProviderCase {
    RestCloudProviderCase {
        label: "Google Drive",
        service_type: ServiceType::GoogleDrive,
        path_scheme: "gdrive://",
        extract_file_id,
        root_id: "root",
        write_parent_id: "PARENT_ID",
        list: ListPageFixture {
            // Pin down by the URL that `createdTime` (#1748) and `shortcutDetails` (#1869) are
            // requested. **If the listing does not request them, the material for listing a
            // shortcut to a folder as a folder never arrives in the first place** — looking only at
            // the response side, the mock puts them in on its own and this goes unnoticed.
            url_pattern: r"^/files\?q=.*createdTime.*shortcutDetails",
            body: r#"{"files":[
                {"id":"11","name":"docs","mimeType":"application/vnd.google-apps.folder"},
                {"id":"22","name":"memo.txt","mimeType":"text/plain","size":"42","modifiedTime":"2024-01-02T03:04:05Z","createdTime":"2023-11-05T09:02:03Z"}
            ]}"#,
            file_modified_epoch: 1_704_164_645,
            // A time different from the modified time (with an equal value, a mix-up would stay green).
            file_created_epoch: 1_699_174_923,
        },
        pagination: PaginationFixture {
            // The first page is the initial request without a pageToken. The URL ends with
            // `orderBy=folder,name` (a continuation request has `&pageToken=...` appended at the
            // end, so the end anchor makes the two mutually exclusive). It returns nextPageToken to
            // continue to the second page.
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

// ─── Reads (provider level) ───────────────────────────────────────────────────

/// When there is more, `list_page` returns `nextPageToken` as the continuation cursor.
///
/// **The parent id that the page was fetched with** is bound into the cursor (#1869). It is needed
/// to rebuild the `q` of the second page with the target's id while enumerating under a shortcut.
/// The common layer only passes this value through, so the spelling is closed within `list_page`.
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

/// 403 + reason=ACCESS_TOKEN_SCOPE_INSUFFICIENT falls to `AuthorizationScopeInsufficient`, which
/// prompts a new sign-in, instead of raw JSON (#665).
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

/// A 403 other than insufficient scope stays as `GoogleDriveError` (with the raw body) as before.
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
            assert!(
                msg.to_string().contains("list_children"),
                "context preserved: {msg}"
            );
            assert!(msg.to_string().contains("403"), "status preserved: {msg}");
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// `get_metadata` looks up a single `/files/{id}` (no folder↔file fallback is needed, unlike Box).
/// It normalizes the `gdrive://{id}` passed in as the copy source to a bare id and hits the API
/// (#462).
#[tokio::test]
async fn test_get_metadata_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // Matches only the bare id `/files/ABC`. If the stripping failed, it would not match
    // `/files/gdrive://ABC` and the test would fail.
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

/// A 404 for a vanished item falls to [`AppError::PathNotFound`] (#1310).
///
/// The self-deletion check of the displayed folder relies on the distinction between "certainly
/// gone" and "undecidable" alone to decide the irreversible action of collapsing and jumping to an
/// ancestor. With a raw `GoogleDriveError` it falls to undecidable and no fallback happens. Graph /
/// Dropbox / Box / WebDAV / SFTP / FTP already return it in the same shape.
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
        AppError::PathNotFound(p) => assert!(p.contains("GONE"), "the target is named: {p}"),
        other => panic!("expected PathNotFound, got {other:?}"),
    }
}

/// Control: a failure **other than** 404 stays as `GoogleDriveError` (with the raw body) as before.
/// If even these were folded into `PathNotFound`, a server failure or insufficient permission would
/// throw the user out of the displayed folder.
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
            assert!(
                msg.to_string().contains("get_drive_file"),
                "context preserved: {msg}"
            );
            assert!(msg.to_string().contains("500"), "status preserved: {msg}");
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// An item in the trash (200 + `trashed: true`) falls to [`AppError::PathNotFound`] (#2165).
///
/// The listing filters with `trashed = false` but `files/{id}` does not look at it, so as it stood
/// both the tag cleanup and the disappearance check of the displayed folder read "exists". In Box
/// an item in the trash is 404 = "does not exist", so this is aligned with that.
///
/// The mock matches only requests whose `fields` contains `trashed` — if it is not requested it
/// does not ride on the response, and there is no material for the decision at all.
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
        AppError::PathNotFound(p) => assert!(p.contains("TRASHED"), "the target is named: {p}"),
        other => panic!("expected PathNotFound, got {other:?}"),
    }
    m.assert_async().await;
}

/// Control: `trashed: false` returns the item as before. A missing `trashed` (a response where it
/// was not requested) is pinned to the same `Ok` by `test_get_metadata_strips_gdrive_scheme`.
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

/// FS level: `try_exists` gives `Ok(false)` for an item in the trash and `Ok(true)` for a live item
/// (#2165). It pins that the `PathNotFound` of `get_metadata` reaches `exists_from_lookup` (#2139)
/// — this is the value the tag cleanup looks at.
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

/// `open_read` normalizes `gdrive://{id}` to a bare id and downloads `/files/{id}?alt=media`
/// (#462, GD→local copy).
#[test]
fn test_open_read_strips_gdrive_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC\?alt=media".to_string()))
        .with_status(200)
        .with_body("hello drive")
        .create();
    // **Not a single round trip is added to the success route** (#1868 / PR#1876 review P2). The
    // name is looked up only when a native format was hit and failed; copy, D&D and hashing of an
    // ordinary file still finish in one round trip as before.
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

/// `open_read` of a native format (Google Docs and the like) gives `GoogleDriveNotDownloadable`
/// (#1868).
///
/// The body is a copy of a measurement (2026-08-26, `?alt=media` on
/// `application/vnd.google-apps.document`) as it is. **The same body comes back even when thrown at
/// a folder**, so this one covers both.
///
/// **No round trip to check the kind was added in #1868.** Box had no signal to catch on and had
/// to fire `/web_links/{id}` (#1864), but with Drive the response body names the reason.
///
/// The one `?fields=` request fired here is the **shortcut lookup of #1869**, for a reason separate
/// from #1868 (retry on the target after a failure). A native format has no `shortcutDetails`, so
/// the target is `None` and **the diagnosis of the first 403 remains as it is**.
///
/// **The name rides on that one request** (PR#1876 review P2). `SHORTCUT_FIELDS` already contains
/// `name`, so no round trip is added for the name — the `expect(1)` of `gd_shortcut_probe` pins
/// that (an implementation that fires a second request for the name would exceed the expected
/// count and fail).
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
    // The lookup of #1869. It is not a shortcut, so the target is `None` and only `name` takes
    // effect.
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
        .expect("a native format cannot be read, so it should be Err");

    match err {
        AppError::GoogleDriveNotDownloadable(name) => assert_eq!(
            name.as_deref(),
            Some("EU5 doc"),
            "the name must be carried so that it is clear which one to export"
        ),
        other => panic!("expected GoogleDriveNotDownloadable, got {other:?}"),
    }
    download.assert();
    probe.assert();
}

/// **The kind decision does not change even when the name cannot be looked up** (PR#1876 review
/// P2).
///
/// The name is a "nice to have", not the reason for the refusal itself. If the original error were
/// swapped for something else when the lookup fails, what the preceding 403 says would be thrown
/// away. It stays `None` and is shown with the wording that does not touch the name
/// (`error-google-drive-not-downloadable`) — **the id is not filled in instead** because
/// `1a2B3c…` is only noise to the user (#1427).
#[test]
fn test_open_read_native_google_doc_without_a_resolvable_name() {
    let mut server = Server::new();
    let _download = server
        .mock("GET", Matcher::Regex(r"^/files/DOC\?alt=media".to_string()))
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .create();
    // The lookup itself fails (a stand-in for a connection loss, expired authentication, 404).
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
        .expect("a native format cannot be read, so it should be Err");

    assert!(
        matches!(err, AppError::GoogleDriveNotDownloadable(None)),
        "it must stay GoogleDriveNotDownloadable even if the name cannot be looked up: {err:?}"
    );
    probe.assert();
}

/// **A 403 for insufficient scope still prompts a new sign-in as before** (#1868).
///
/// The fix for this issue adds one more rule to the same 403, so this pins that it does not eat the
/// branch that existed earlier. If this were reversed, when the permission is truly insufficient
/// the user would be told to "export in the browser", a misdirection in the opposite direction of
/// #1868.
#[test]
fn test_open_read_scope_insufficient_still_asks_for_relogin() {
    let mut server = Server::new();
    // The lookup of #1869 fires regardless of the kind of failure. If it is not a shortcut,
    // **the first failure** is returned as it is, so the insufficient-scope diagnosis does not turn
    // into "could not look up the target".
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

/// **Even if `fileNotDownloadable` is contained, it is not mapped unless the status is 403**
/// (#1868).
///
/// The decision consists of two things, "is that spelling present" and "is it a 403"; if it were
/// loosened to look only at `contains`, this test would return the same answer. Drive returns this
/// reason only with a 403 even by measurement (`?alt=media` / `export`), so it is made explicit
/// that the status is part of the rule too.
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
        AppError::GoogleDriveError(msg) => {
            assert!(msg.to_string().contains("500"), "status preserved: {msg}")
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
    probe.assert();
}

/// For a single-segment Google Drive path, walks the ancestors **up to the root** to make a chain
/// (#1778. The first parent of the multiple-parents model is adopted).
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
            // The parent is the root (root), so the display name is normalized to "Google Drive".
            assert_eq!(
                segments[0],
                ("root".to_string(), "Google Drive".to_string())
            );
            assert_eq!(segments[1], ("11".to_string(), "docs".to_string()));
        }
        other => panic!("expected GoogleDrive variant, got {other:?}"),
    }
}

/// However many levels of ancestors there are, it walks up to the root (#1778). One `files.get` is
/// needed per level.
///
/// **`parents` returns only the id of the direct parent**, so the names have no choice but to be
/// looked up again for every level (this is where it differs from Box, where `path_collection`
/// returns all levels). When it stopped at one level, the "location" of a file placed deep could
/// show only one parent folder's worth.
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

/// Ancestors are **looked up only once** — even when two items in the same folder are completed in
/// succession, the `files.get` of the shared ancestor finishes in one call (#1778).
///
/// The cross-cutting aggregation of tags requests a completion for each item, so if this does not
/// work the round trips become count × depth. It also checks as a pair that **the origin item
/// itself is not remembered** (remembering it would only drag along a file rename).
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
                assert_eq!(segments.len(), 3, "the chain of {id} reaches the root");
                assert_eq!(segments[1], ("work".to_string(), "work".to_string()));
            }
            other => panic!("expected GoogleDrive variant, got {other:?}"),
        }
    }
    first.assert();
    second.assert();
    // The ancestor shared by the 2 items is returned from the memo.
    shared.assert();
}

/// If a `files.get` midway fails, the input is returned **as it is** (#1778).
///
/// Returning the chain up to that point would make an "absolute location that starts midway". And
/// since it is self-consistent, even the receiving side's matching (`item_location_of` compares it
/// with the address bar) cannot notice — a place with the upper levels gone would be shown on the
/// screen as a correct location.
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

/// It stops even on a response where the parent points to itself (#1778). A chain that hit the limit
/// is not closed, so it is not used.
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

/// **The real id of the root** that `parents` returns is aligned to `("root", "Google Drive")`
/// (#1778).
///
/// What Drive returns is not the `root` alias but the real id, so if it were put in as it is, the
/// head would be `(0AJ…, "マイドライブ")` (Drive's own name for My Drive, in Japanese). The head
/// of the same place reached by descending from the tree is `("root", "Google Drive")`, so
/// **the same place gets two spellings** and the address bar, the breadcrumbs and the "location"
/// column disagree depending on the route (the same shape as #1779).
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
    // `fileId=root` is an alias. The real id becomes known here (it does not change per account).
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

/// An item with no parent at all (one placed in "Shared with me") is returned as it is, because its
/// own single level is a **complete chain** (#1778). It is correct that no location is shown.
///
/// It is returned as it is **after checking that it differs from the real id of the root** — if it
/// were treated as the root merely because it "has no parent", a shared item would look as if it
/// were placed directly under the root of the account.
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

// ─── Writes (provider level) ──────────────────────────────────────────────────

/// `create_dir` creates with `POST /files` and returns the new real id (essential for propagating
/// the parent in a nested copy).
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
    // Create "sub" directly under the parent id. The parent and the name are passed separately
    // (#1855).
    let created = provider
        .create_dir(&http!(client, url), Path::new("PARENT_ID"), "sub")
        .await
        .expect("create_dir should succeed");

    assert_eq!(created, PathBuf::from("NEW_DIR_ID"));
}

/// **The parent id does not break even for a name containing separators** (#1855).
///
/// Drive allows `/` and `\` in an item name. Previously `create_dir` received "a single path that
/// concatenated the parent and the name" and split it back with `Path::file_name()` /
/// `Path::parent()`, so for `a/b` the name became `b` and the parent became `PARENT_ID/a` (a
/// nonexistent id), and `POST /files` failed with 404. The Windows `Path` also treats `\` as a
/// separator, so **a backslash splits the same way**.
///
/// What is measured is not the spelling but **the contents of the request** — that `name` is as
/// typed and `parents` is the parent id itself. If this reverted to splitting back, both `name` and
/// `parents` would change at the same time, so checking the body for an exact match always fails.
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
            .unwrap_or_else(|e| panic!("create_dir({name:?}) failed: {e}"));

        assert_eq!(created, PathBuf::from("NEW_DIR_ID"), "name: {name:?}");
        m.assert_async().await;
    }
}

/// If the parent's spelling is empty, it is created at the root of My Drive (`root`) (the default
/// from before).
///
/// This pins that the fallback remains even after the split-back was dropped — the branch that was
/// decided by whether `parent()` returned `None` has been moved to whether the result of
/// `extract_file_id` is empty.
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

/// An empty name is rejected without a round trip (a request with nothing to create is not thrown
/// at Drive).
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
        .expect_err("it must fail without a name");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "it must be returned as InvalidPath: {err:?}"
    );
    never.assert_async().await;
}

/// `resolve_existing` (via WritableFileSystem) parses the minimal response `{"files":[{"id":...}]}`
/// (which, for fields=files(id), contains no name/mimeType) and returns the real id. Receiving it
/// as a DriveFile would cause a JSON parse error, so this prevents a regression of the review
/// finding P1 of #455.
#[test]
fn test_resolve_existing_matches_name() {
    let mut server = Server::new();
    // Loosely check only that it contains the name-filter query (`name = 'foo.txt'`).
    // The requested fields are the same as the listing (extended from `files(id)` in #1153), so the
    // response has the same shape as the listing.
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

/// The `q` of collision detection **also escapes backslashes** (#1855. Found in-app).
///
/// Drive reads `\` as the escape character in a string literal of `q`. Embedding `x\y` as it is
/// gives `name = 'x\y'`, and `\y` is an invalid escape, so **400 Invalid Value** is returned
/// (measurement 2026-08-25, real account). This is an FS where `\` can be in a name, so reaching
/// it is nothing special — it shows up on **the first attempt to copy a folder with such a name**.
///
/// What is measured is not the spelling but **the `q` that was sent out** (after percent-encoding).
/// It fails if `%5C%5C` goes back to a single one. The `a\'b` that has both is also checked because,
/// with the reverse order of setting aside, it would become `\\'` and the literal would close (this
/// binds the same concern as the unit test of `escape_drive_literal` from the side of the actual
/// request).
#[test]
fn resolve_existing_escapes_backslashes_in_the_name() {
    // (name, the percent-encoded literal that should appear in `q`)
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
            .unwrap_or_else(|e| panic!("resolve_existing({name:?}) failed: {e}"));
        assert_eq!(found, Some(PathBuf::from("HIT")), "name: {name:?}");
        m.assert();
    }
}

/// The lookup for a file leaves folders out in the query itself (#3423). Fails when: only the first
/// match of the name is asked for, which may be the folder.
#[test]
fn resolve_existing_file_asks_for_files_only() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/files")
        .match_query(Matcher::UrlEncoded(
            "q".to_string(),
            "'PARENT_ID' in parents and name = 'docs' and trashed = false and mimeType != \
                 'application/vnd.google-apps.folder'"
                .to_string(),
        ))
        .with_status(200)
        .with_body(r#"{"files":[{"id":"HIT","name":"docs","mimeType":"text/plain"}]}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing_file(Path::new("PARENT_ID"), "docs")
        .unwrap();
    assert_eq!(found, Some(PathBuf::from("HIT")));
    m.assert();
}

/// An empty page that announces another one is not the end (#3423): Drive may send one before the
/// match. Fails when: the continuation token is not asked for or not followed.
#[test]
fn a_lookup_by_name_follows_an_empty_page() {
    let mut server = Server::new();
    let first = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*nextPageToken.*pageSize=1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"nextPageToken":"P 2","files":[]}"#)
        .expect(2)
        .create();
    let second = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files\?q=.*&pageToken=P%202$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"files":[{"id":"HIT","name":"docs","mimeType":"text/plain"}]}"#)
        .expect(2)
        .create();

    let fs = create_test_fs(&server.url());
    let dir = Path::new("PARENT_ID");
    let hit = Some(PathBuf::from("HIT"));
    assert_eq!(fs.resolve_existing_file(dir, "docs").unwrap(), hit);
    assert_eq!(fs.resolve_existing(dir, "docs").unwrap(), hit);
    first.assert();
    second.assert();
}

/// Returns `None` when no item of the same name exists.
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

/// `rename` updates the name with `PATCH /files/{id}` (a single endpoint). It normalizes
/// `gdrive://{id}` to a bare id (#462).
///
/// When the current modified time could not be read, **only `name` is sent** (#1845). If it were
/// filled with the current time on the grounds that there is no value to put in, it would look as
/// if "the date-times are aligned" while in fact only the rename time had been written (the same
/// convention as `copy_one`).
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

/// **A rename advances the modified time, so the current date-time is put in the same PATCH to
/// cancel it** (#1845).
///
/// Measurement 2026-08-23: a PATCH of only `{"name":...}` made `modifiedTime` the current time, and
/// adding `modifiedTime` to the same body preserved it. Firing `update_modified_time` after the
/// rename gives the same result but adds one round trip, so it also watches that there is **just
/// one PATCH**.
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

/// `delete_one` deletes with `DELETE /files/{id}` (a single endpoint).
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

/// `move_one` uses the multiple-parents model: it GETs the current parents and re-parents with
/// `addParents`/`removeParents`.
#[tokio::test]
async fn test_move_one_multi_parent() {
    let mut server = Server::new_async().await;
    // Fetch the current parents (fields=parents).
    let _get = server
        .mock(
            "GET",
            Matcher::Regex(r"^/files/20\?fields=parents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"parents":["OLD_PARENT"]}"#)
        .create_async()
        .await;
    // The re-parenting PATCH: addParents=NEW_PARENT, removeParents=OLD_PARENT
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

/// `update_modified_time` also normalizes `gdrive://{id}` to a bare id and does
/// `PATCH /files/{id}` (#462).
#[tokio::test]
async fn test_update_modified_time_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // Matches only the bare id `/files/ABC`. If the stripping failed, it would not match
    // `/files/gdrive://ABC` and the test would fail.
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

/// A date before 1970 reads back as that date, not 1970-01-01 (#3457): otherwise Undo of the next
/// change writes 1970 over the stored 1960. One before 1601 is no date rather than a panic.
#[test]
fn a_date_before_1970_reads_back_as_that_date() {
    let file: crate::infrastructure::google_drive_filesystem::models::DriveFile =
        serde_json::from_str(
            r#"{"id":"A","name":"old.txt","mimeType":"text/plain","modifiedTime":"1960-01-01T12:00:00.250Z","createdTime":"0001-01-01T00:00:00Z"}"#,
        )
        .expect("DriveFile should deserialize");
    let item = file.to_file_item();
    assert_eq!(
        item.last_modified,
        Some(
            std::time::SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(315_576_000)
                + std::time::Duration::from_millis(250)
        )
    );
    assert_eq!(item.created, None);
}

/// A date before 1970 is sent as that date, not as 1970-01-01 (#3457). Before the fix the body was
/// `1970-01-01T00:00:00+00:00`, mockito returned 501 for the unmatched body and this failed.
#[tokio::test]
async fn update_modified_time_sends_a_date_before_1970() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .match_body(Matcher::Json(serde_json::json!({
            "modifiedTime": "1960-01-01T12:00:00.250+00:00"
        })))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"foo.txt","mimeType":"text/plain"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = GoogleDriveProvider::create();
    // 1960-01-01T12:00:00.250Z.
    let mtime = std::time::SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(315_576_000)
        + std::time::Duration::from_millis(250);
    provider
        .update_modified_time(&http!(client, url), Path::new("gdrive://ABC"), mtime)
        .await
        .expect("a date before 1970 is sent as is");
    mock.assert_async().await;
}

/// Even with an unknown size × a write amount that is a multiple of `SESSION_CHUNK_SIZE`, the
/// `308 Resume Incomplete` (= incomplete) for the last chunk is not treated as a success
/// (prevents a regression of #1553).
///
/// The old implementation inferred the end from the channel disconnection, and for a multiple it
/// deterministically missed it with `is_last=false`. GD regards a 308 with `is_last=false` as
/// "intermediate chunk accepted", so **an incomplete upload was passing as a success**.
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
    // Intermediate chunk (total size not yet fixed): 308 means accepted and continue.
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
    // Last chunk: the total size is fixed, and a 308 means incomplete → failure.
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
        // size_hint = None → the session route (the contract that leans toward the side that may
        // exceed 4 MB).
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
            "a 308 on the last chunk means incomplete, so it should propagate as a failure"
        );
    })
    .await
    .expect("blocking upload task should not panic");

    first.assert_async().await;
    last.assert_async().await;
}

// ─── Progress display names (FS level, via the count loop) ───────────────────────

/// The progress callback of a delete carries the real name passed by the caller, not the file_id
/// (#467). GD cannot derive the real name from the flat `gdrive://{id}` path, so the name that was
/// carried around is used.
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

/// When there are no names, the file_id is shown as a fallback as before (backward compatibility
/// of #467).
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

/// `DELETE /files/{id}` bypasses the trash, so permanent deletion is declared (#862).
#[test]
fn test_declares_permanent_delete() {
    assert!(GoogleDriveProvider::create().deletes_permanently());
}

/// Normal deletion sends to the trash and can be undone (#2712). The ID does not change, so it can
/// be restored.
#[test]
fn test_declares_restorable_trash() {
    assert!(GoogleDriveProvider::create().trashes_restorably());
    let server = Server::new();
    assert!(create_test_fs(&server.url()).supports_trash_restore());
}

/// Normal deletion is `PATCH {"trashed":true}`, not `DELETE`. The return is `trash == src`
/// (#2712). If it stayed permanent DELETE would be called, and if trashed were empty there would be
/// no material for Undo.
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

/// Permanent deletion (`delete_items_permanently_partial`) sends `DELETE` without turning into a
/// trash (#2712).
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

/// Permanent deletion (`delete_items_permanently`) also sends `DELETE` without turning into a
/// trash (#2712). The default implementation delegates to `delete_items` (trash), so this fails if
/// the override comes off.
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

/// Restoring does `PATCH {"trashed":false}` on each item (#2712).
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

/// A sequence of `TrashedItem` with `trash == src` (the shape of Google Drive).
fn ti(v: &[&str]) -> Vec<TrashedItem> {
    v.iter()
        .map(|p| TrashedItem {
            src: PathBuf::from(p),
            trash: PathBuf::from(p),
        })
        .collect()
}

/// Even if the 1st item fails (other than with 404), the 2nd continues; only what could be restored
/// goes into `restored`, the failed item goes into neither (so it can be retried), and the first
/// failure is returned (#2712).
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
        "a transient failure is not settled as \"gone\""
    );
    assert!(result.is_err());
}

/// A 404 on untrash is an item that is gone from the trash too = `gone` (`PathNotFound`). An item
/// with 200 is `restored` (#2712).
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

/// For an item whose `src` and `trash` differ, the restoring PATCH hits only the key (`trash`) and
/// the results are also returned by the key (#2713). Fails on: an implementation that hits `src` or
/// pushes `src` into `restored`.
/// (GD's `untrash_one` does not use `src`, so only `src` is given a different ID to tell them
/// apart. That `src` is delivered at all is checked by the stub provider of
/// `rest_cloud_filesystem::trash_key_tests`.)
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

/// If the cancel flag is set, not a single PATCH is sent, the results are empty, and the error is
/// `OperationCancelled` (#2712).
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

// ─── External open (#858) ─────────────────────────────────────────────────────

/// The browser URL uses the `webViewLink` of `files.get` as it is.
/// Synthesizing from the ID (`open?id=`) would not give the correct editor URL for each document
/// kind.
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

/// An item for which `webViewLink` is not returned becomes an error instead of doing nothing (the
/// caller notifies with a toast).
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

/// Google Drive has no direct Office link, so execution always falls to the browser route (#858).
/// `document_url` must be an immediate `Err` without hitting the API (no wasted round trip is
/// made).
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://www.googleapis.com/drive/v3");
    assert!(fs.document_url(&PathBuf::from("gdrive://ABC")).is_err());
}

// ─── Collision resolution of copy/move within the same account (#1153) ───────
//
// `supports_native_transfer()` defaults to `true`, so this route does not pass through the common
// layer's `cross_fs_copy_items` (= the place that asks about conflicts). Google Drive **allows the
// same name within one folder**, so unless it is detected, a collision is not even an error and two
// items of the same name are silently created.

/// The name-filter search (`pageSize=1`) directly under the destination `PARENT_ID`. `a.txt` is
/// already there with id `9`.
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

/// Fetching the copy source, for the comparison material (#801) and the modified time carried over
/// to the copy (#1835).
///
/// `modifiedTime` is set to **a past that cannot be confused with the transfer time**. With a value
/// close to the current time, the body match would pass even if the implementation put in `now`
/// without looking at the source.
fn gd_source_metadata(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(
            r#"{"id":"10","name":"a.txt","mimeType":"text/plain","size":"9","modifiedTime":"2001-02-03T04:05:06Z"}"#,
        )
        .create()
}

/// The modified time that [`gd_source_metadata`] reports, written in the spelling that rides on the
/// Drive body.
const GD_SOURCE_MODIFIED: &str = "2001-02-03T04:05:06+00:00";

/// A [`std::time::SystemTime`] of the same time as [`GD_SOURCE_MODIFIED`] (for tests that call the
/// provider directly).
fn gd_modified_time() -> std::time::SystemTime {
    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106)
}

/// When overwrite is chosen, Google Drive's copy has no replace equivalent, so it copies **after
/// deleting the existing id** (unless it is deleted, two items of the same name remain).
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    // The first name search (collision detection) returns only the existing one.
    let probe = gd_conflict_probe(&mut server).expect(1);
    let _src = gd_source_metadata(&mut server);
    // The enumeration for checking whether a temporary name is free.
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
            // An overwrite is also a **new object** created under a temporary name, so unless the
            // date-time is put in it becomes the transfer time.
            "modifiedTime": GD_SOURCE_MODIFIED,
        })))
        .with_status(200)
        .with_body(r#"{"id":"100","name":"a.txt.nextfiler-replacing","mimeType":"text/plain"}"#)
        .expect(1)
        .create();
    // The second name search is after the transfer, so the actual item with the temporary name is
    // returned (mockito moves in creation order, from a mock whose expect is used up to the next
    // mock).
    let placed = server
        .mock("GET", Matcher::Regex(r"^/files\?q=.*pageSize=1$".to_string()))
        .with_status(200)
        // **The date-time that the placed item reports is made the transfer time.** If it were the
        // same value as the source, even an implementation that "reads the placed item and sets it
        // back" would pass the test — with a real account that shape broke on an overwrite move
        // (`move_one` puts in the temporary name = the date-time has already jumped at the point of
        // carrying).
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
    // **A rename advances the modified time** (measurement 2026-08-23: the `PATCH {name}` of Drive
    // makes `modifiedTime` the current time), so the source's date-time is put in the same PATCH to
    // cancel it (#1835 / #1845). Without it, the result of the same copy would split on nothing but
    // "whether the same name exists at the destination". **One PATCH** — not 2 round trips that set
    // the name and then put it back.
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
    // It is a flat id, so the real name is taken from the `names` that the caller carries around
    // (#467).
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

/// When the source cannot be read, its kind is unknown, so the overwrite stops **before anything is
/// sent** (the owner's decision in #3423). Taking it for a file would delete the existing file for what
/// may be a folder.
#[test]
fn copy_items_overwrite_stops_when_the_source_is_unreadable() {
    let mut server = Server::new();
    let _probe = gd_conflict_probe(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(500)
        .with_body(r#"{"error":{"message":"boom"}}"#)
        .create();
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();
    let delete = server.mock("DELETE", "/files/9").expect(0).create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    let result = fs.copy_items(
        &[PathBuf::from("gdrive://10")],
        Some(&names),
        None,
        Path::new("PARENT_ID"),
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(result.is_err());
    copy.assert();
    delete.assert();
}

/// "Keep both" puts the alternative name decided by `resolve_duplicate_name` into the `name` of the
/// copy. The free-name check is done by enumerating the destination folder (`pageSize=1000`).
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

/// **No round trip is added to a move that does not change the name** (#1835).
///
/// The move itself is only a parent swap and does not move the modified time (measurement
/// 2026-08-23). The date-time moves only when `name` is put in — "keep both" and the temporary name
/// of an overwrite — so looking up the source on a plain move would be pure waste. **What is
/// watched is "not looking it up"** (`expect(0)`); an implementation that looks it up and then
/// discards it stays green if only the sent content is checked.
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
    // `get_metadata` requests `fields=id,name,...`. It is a different thing from `fields=parents`
    // (the current parents that a move looks up), so this regular expression tells them apart.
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

/// **The modified time is protected even on an overwrite move** (#1835).
///
/// The move itself is a parent swap, so it does not move the date-time (measurement 2026-08-23: the
/// PATCH of `addParents` / `removeParents` preserves `modifiedTime`). What moves it is **the rename
/// in the cleanup of the overwrite**, and the `PATCH {name}` of Drive advances `modifiedTime` to the
/// current time. That is, only when "the same name exists at the destination" does the date-time of
/// the carried file turn into the move time.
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
    // Re-parent under the temporary name (= the body of the move).
    let moved = server
        .mock(
            "PATCH",
            Matcher::Regex(r"^/files/10\?.*addParents".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"id":"10"}"#)
        .expect(1)
        .create();
    // The actual item with the temporary name after the transfer. **Being a move, the id is the same
    // as the source**, but the date-time has already jumped to the transfer time — because a move
    // under a temporary name puts `name` in the same PATCH = it is also a rename (measured). This
    // value pins that an implementation that reads this and sets it back would not fix it.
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
    // The source's date-time rides on **the same PATCH as the rename** (#1845). It is not 2 round
    // trips that set the name and then put it back.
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

/// The "keep both" of a move puts `name` in the body of the parent-swapping PATCH and finishes in
/// one round trip.
///
/// **Once `name` is put in, it is also a rename**, so the source's modified time is put in the same
/// body (#1835. Measurement 2026-08-23: the date-time is preserved with just the parent swap, but
/// adding `name` makes it the current time. It was also measured that adding `modifiedTime` to the
/// same body preserves it = no round trip is added).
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
    // Fetch the current parents (fields=parents).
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
        // `Matcher::Json` is not used for the body match — if `name` fails to be put in, the PATCH
        // body becomes empty, and the JSON parse on the mockito side panics at `unwrap()` and takes
        // down the whole test process (it does not stop at a "mismatch").
        // The `+` of `+00:00` in the date-time is a regex metacharacter, so only the part before
        // the offset is looked at.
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

/// With no collision, neither a delete nor an alternative name is interposed, and it finishes with
/// one copy **that carries the source's modified time** (#1153 / #1835).
///
/// `files.copy` creates a new object, so unless `modifiedTime` is sent Drive puts in the copy time.
/// This route is a native transfer and does not pass through `cross_fs_copy_items`, so the
/// write-back of #1827 does not run — unless it is put in here, the date-time is lost.
///
/// The body is checked with `Matcher::Json` (exact match). With `PartialJson`, an extra field being
/// added would go unnoticed.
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
    // No collision = no comparison material is needed, so this fetch runs **only for the modified
    // time**.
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

/// **The copy succeeds** even when the source's modified time cannot be read (#1835).
///
/// The bytes are about to be carried, so showing "the copy failed" on the grounds that the material
/// for the date-time is incomplete would be contrary to the facts (the same as the write-back of
/// #1486 / #1827 being best effort). A source with no date-time (an item that returns no
/// `modifiedTime`) is treated the same way, and **is not filled with the current time**.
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

// ─── Hierarchy-reproducing copy of folders (#1844) ────────────────────────────
//
// The `files.copy` of Drive does not accept folders (measurement 2026-08-23, real account:
// `403 {"errors":[{"reason":"cannotCopyFile"}]}`). `copies_folders()` is made false so that the
// common layer replaces it with **creating a container + copying what is underneath one item at a
// time**. The bytes stay on the server side.

/// Builds the JSON body of a folder (for the response of a listing / metadata).
fn gd_folder(id: &str, name: &str) -> String {
    gd_folder_at(id, name, "2001-02-03T04:05:06Z")
}

/// The version of [`gd_folder`] that specifies the modified time. It gives each container a
/// different value and is used to measure even **which date-time was passed to which container**
/// (#1854).
fn gd_folder_at(id: &str, name: &str, modified: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","modifiedTime":"{modified}"}}"#
    )
}

/// Builds a [`std::time::SystemTime`] from seconds since the UNIX epoch.
fn gd_time(secs: u64) -> std::time::SystemTime {
    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

/// The enumeration directly under `parent_id` (`pageSize=1000`). It can be told apart from the
/// name filter of collision detection (`pageSize=1`) by the end of the URL, so the two are not
/// mixed up even though both are `/files`.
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

/// The creation of a container with `POST /files`. **The body is checked for an exact match** —
/// with `PartialJson`, a stray `modifiedTime` would go unnoticed (see
/// `copy_items_creates_the_folder_without_a_modified_time` below).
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

/// The name-filter search that returns no collision (no item of the same name at the destination).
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

/// **Copying a folder does not fire `files.copy`; it creates a container and reproduces what is
/// underneath** (#1844).
///
/// Measurement 2026-08-23 (real account): `POST /files/{folderId}/copy` is 403 `cannotCopyFile`.
/// Files became carriable including their date-time in #1835, but folders could not be carried at
/// all.
///
/// **The crux is putting `.expect(0)` on `POST /files/10/copy`** — if only "a container was
/// created" were looked at, an implementation that creates the container and then also fires copy
/// (= which fails) would stay green.
///
/// The files underneath get **the modified time the enumeration returned, as it is** (#1835). This
/// can be satisfied with zero round trips — the value passed to `copy_one` is already held by the
/// listing's `FileItem`.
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
    // It must not try to copy the folder itself.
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
    .expect("copying a folder must succeed");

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

/// **A folder whose name contains `/` can be copied too** (#1855).
///
/// The hierarchy-reproducing copy of #1844 has the shape "create a container and carry what is
/// underneath one item at a time", so the creation of the container goes straight through
/// `create_dir`. In the days of concatenating and then splitting back, copying an `a/b` created in
/// the Drive Web UI with NextFiler gave `{"name":"b","parents":["PARENT_ID/a"]}` and failed with
/// 404.
///
/// This is **the only real entry point** for `copy_tree` — `copy_one` refuses a folder with 403
/// (`copies_folders()` is false), so the container is always created by `create_dir`. It goes as far
/// as checking that the files underneath are copied with the container's real id (`200`) as the
/// parent because, if the parent id were broken, what is underneath would be dragged down with it.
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
    // The container carries the name as it is, and the parent is the id of the destination folder
    // itself.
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
    .expect("a folder whose name contains a separator must be copyable too");

    probe.assert();
    src.assert();
    root.assert();
    list_root.assert();
    copy_memo.assert();
}

/// **Returns the `(real id, source's modified time)` of the reproduced containers to the job layer**
/// (#1854).
///
/// The only one that knows the container's real id is the FS that fired `create_dir`, and it cannot
/// be pointed at from the relative segment sequence that the job layer takes before the transfer
/// (`transfer_timestamps::collect_source_dir_times`) — `gdrive://{parent}/{name}` becomes an
/// invalid id. That is why the gate of the pre-scan (`dest_addressable_by_path`) is false for
/// Google Drive, and **that route does not run in the first place**.
///
/// **The crux is putting `.expect(0)` on `PATCH /files/200`** — if the FS wrote back by itself here,
/// there would be exactly one route that restores the folder's date-time even when the setting
/// `preserve_dir_timestamps` is OFF. What is returned is only the fact, and whether to use it is
/// decided by the job layer.
///
/// The parent (`200`) and the child (`201`) are given **separate date-times** so that an
/// implementation that hands one value to all containers does not stay green. The order is **the
/// parent first** (`apply_modified` applies it in reverse).
#[test]
fn copy_items_partial_reports_the_reproduced_folders_with_their_source_times() {
    let mut server = Server::new();
    let _probe = gd_no_conflict(&mut server);
    let _src = server
        .mock("GET", Matcher::Regex(r"^/files/10\?fields=".to_string()))
        .with_status(200)
        .with_body(gd_folder("10", "docs"))
        .create();
    // The FS does not write back the containers' date-times by itself (the job layer looks at the
    // setting and decides).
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
    result.expect("copying a folder must succeed");

    assert_eq!(
        outcome.reproduced_dir_times,
        vec![
            // The parent first. Pointed at by the real id (bare id) that `create_dir` returned.
            (PathBuf::from("200"), gd_time(981_173_106)),
            (PathBuf::from("201"), gd_time(1_118_131_750)),
        ]
    );
    // The actual destinations remain uncaptured (outside Undo). Even if one side is empty, the other
    // is returned.
    assert!(outcome.dests.is_empty());
    root.assert();
    sub.assert();
    no_patch.assert();
}

/// **Even if it fails midway, the part for containers already created is returned** (#1854, the
/// same shape as #1720).
///
/// The containers are already at the destination, so the date-times up to that point can be
/// aligned. If it were folded into a `Result`, only the folders of a partially carried tree would
/// stay at the transfer time.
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
    // Only the copy of the deepest file fails. The 2 containers were finished before that.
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

    assert!(
        result.is_err(),
        "it must return a failure when the copy underneath fails"
    );
    assert_eq!(
        outcome.reproduced_dir_times,
        vec![
            (PathBuf::from("200"), gd_time(981_173_106)),
            (PathBuf::from("201"), gd_time(1_118_131_750)),
        ],
        "containers finished before the failure must be returned"
    );
    root.assert();
    sub.assert();
}

/// **Progress counts "the items created at the destination"** (#1844).
///
/// It reports 4 times even though the top-level count is 1. If `processed_items` were fixed to
/// "which item number this is", the copy of a single folder would stay at `processed_items == 0`
/// to the end, and **the progress dialog would not appear until the end** — the display condition
/// is `processed_items > 0 || total_bytes > 0`, and a server-side transfer has no bytes (the reveal
/// of `file_operation_controller`).
///
/// Being able to exceed `total_items` is the same way of counting that the streaming route
/// (`job_manager::copy_one_item` advances `processed_items` for each file underneath) already
/// takes. To know the total of the tree in advance there is no choice but to enumerate everything
/// underneath one extra time.
///
/// The name is that of **the item being created now** (the container's name for a container, the
/// child's name for something underneath).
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
    .expect("copying a folder must succeed");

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

/// **No modified time is put on the container that was created** (#1835 / #1486).
///
/// The modified time of a carried **folder** is a separate matter handled by the
/// `preserve_dir_timestamps` of #1486. If it were restored here without looking at the setting,
/// there would be exactly one route that restores the folder's date-time even with the setting OFF.
/// The source's metadata has `modifiedTime` (`gd_folder` puts it in), so an implementation that
/// passes it straight through into the body of the container creation fails here.
///
/// **The body is checked with `Matcher::Json` (exact match).** With `PartialJson`, an extra field
/// being added would go unnoticed — before this Issue, "the body of the refused `files.copy` has no
/// date-time" was watched for the same reason.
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
    .expect("copying an empty folder must succeed");

    create.assert();
}

/// **It stops even when copied into itself** (#1844).
///
/// By the app's convention, dropping a copy under itself is allowed (the self/child constraint of
/// `evaluate_drop` is limited to move). Recursing naively, at the moment `sub` is enumerated the
/// duplicate just created would appear and **folders would keep increasing without limit** — an
/// accident of the kind that makes endless garbage in the user's Drive. A flat-id kind cannot hold
/// path containment, so the form of rejecting at the entry point, like S3, cannot be taken.
///
/// This listing **returns the id issued by the container creation as a child, as it is** (what
/// actually happens when the destination is under the source). If the termination condition
/// disappears, this listing is fetched once more and the `expect(1)` is broken.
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
    // When the source is enumerated, the container just created (id `200`) appears as a child.
    let list_src = gd_children(&mut server, "10", &gd_folder("200", "docs"));
    // It does not go and peek inside the container that was created.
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
    .expect("a copy into itself must also end in finite time");

    create.assert();
    list_src.assert();
    list_created.assert();
}

/// **It can be canceled midway through the hierarchy** (#1844).
///
/// Copying a deep tree runs as many API round trips as there are items, so if it were checked only
/// at the top-level boundary, the "Cancel" that was pressed would not take effect until the end.
/// The token is set in **the progress notification right after the container is created** — the
/// only observation point that can deterministically reproduce "set midway"; if it were set before
/// running, the outer check of `copy_all` would catch it first and bypass the check inside the
/// recursion.
///
/// It also checks that **the enumeration underneath does not run at all** (review P2). With only a
/// per-child check, it would stop only after collecting all the pages — the `pageSize` of Drive is
/// 1,000, so for a folder with many children it would be after fetching many continuation pages,
/// and the cancel that was pressed would go unanswered for a long time. `list_all_on` looks at the
/// top of the loop, so it returns **before going to fetch the 1st page**.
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
        "the cancellation must propagate: {result:?}"
    );

    create.assert();
    list.assert();
    child_copy.assert();
}

/// **Duplicating (`duplicate_item`) goes through the same route too** (#1844).
///
/// The routes by which a folder reaches `copy_one` are three — "copy", "the temporary name of an
/// overwrite" and "duplicate" — and **counted by verb they look like two**. If only duplicate
/// called `copy_one` directly, on the day copy was fixed only duplicate would still fail with 403.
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
    .expect("duplicating a folder must succeed");

    folder_copy.assert();
    create.assert();
    list.assert();
}

/// If the folder duplicate is called with the cancel flag **set first**, the container
/// (`create_dir`) is created but the enumeration underneath (`list_all_on`) stops at the entry of
/// the page boundary (#2066 PR#2067 review P1).
///
/// The synthesized path `gdrive://PARENT_ID/docs~1` cannot be resolved with `exists` (Google Drive
/// is a flat id, as the doc of `resolve_existing` states), so the return value `.0` carrying **the
/// container's real id** is the only material for the Undo history.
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
    // The `list_all_on` right after the container is created looks at the cancellation before
    // entering the loop, so it does not even go to fetch the 1st page (0 enumerations. The
    // `duplicate_item_reproduces_a_folder` above takes `expect(1)` on the same URL).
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
        "it must return with a cancellation: {res:?}"
    );
    assert_eq!(
        made,
        Some(PathBuf::from("200")),
        "the container's real id must be returned as the partial product"
    );

    folder_copy.assert();
    create.assert();
    list.assert();
}

/// A folder does not replace an existing **file** of its name (#3423). Google Drive's deletion does not
/// go through the trash, so the file would be gone for good.
///
/// Fails when: a container is created or the folder is re-linked, or the existing file is deleted.
#[test]
fn an_overwrite_of_a_file_by_a_folder_is_refused() {
    for is_move in [false, true] {
        let mut server = Server::new();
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
        let create = server.mock("POST", Matcher::Any).expect(0).create();
        let update = server.mock("PATCH", Matcher::Any).expect(0).create();
        let delete = server.mock("DELETE", Matcher::Any).expect(0).create();

        let fs = create_test_fs(&server.url());
        let ui = crate::tests::mocks::FixedChoiceDelegate(
            crate::domain::job_ui::OverwriteChoice::Overwrite,
        );
        let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
        let names = vec!["docs".to_string()];
        let srcs = [PathBuf::from("gdrive://10")];
        let dest = Path::new("PARENT_ID");
        if is_move {
            fs.move_items(
                &srcs,
                Some(&names),
                None,
                dest,
                None,
                &mut conflict,
                None,
                None,
            )
        } else {
            fs.copy_items(
                &srcs,
                Some(&names),
                None,
                dest,
                None,
                &mut conflict,
                None,
                None,
            )
        }
        .expect("a refusal does not end the transfer");

        create.assert();
        update.assert();
        delete.assert();
        assert_eq!(conflict.refused().len(), 1, "move={is_move}");
        assert_eq!(
            conflict.refused()[0].detail,
            crate::domain::file_system::FailureDetail::other_kind()
        );
    }
}

/// Duplicate (`duplicate_item`) also creates a new object just like copy, so it carries over the
/// source's modified time (#1835).
///
/// A local duplicate keeps the date-time through the shell transfer, so unless they are aligned,
/// the same "duplicate" would split depending on the FS.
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

/// **The F2 rename does not advance the modified time** (#1845).
///
/// A rename on local, SFTP, FTP and WebDAV does not change the modified time, yet the `PATCH
/// {name}` of Drive advances `modifiedTime` to the current time (measurement 2026-08-23). **The
/// result of the same F2 would split depending on the FS**, so the value from before the rename is
/// looked up and put in the same PATCH. The round trips grow by one GET's worth.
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

/// **Renaming a folder does not advance the modified time either** (#1845).
///
/// The transfer side (`copy_one` / `move_one`) excludes folders because a server-side transfer
/// cannot hold the destination's real id. A rename points at the existing item as it is, so that
/// constraint does not apply, and by measurement too the `PATCH {name}` of a folder advances the
/// date-time in the same way, and adding `modifiedTime` preserved it (2026-08-23). **If the
/// transfer's "folders are out of scope" were reused as it is, only this route would remain
/// unfixed.**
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

/// **Keeps the sub-second part** (#1845 review P2).
///
/// The `modifiedTime` of Drive has milliseconds (measurement 2026-08-23:
/// `2026-08-23T13:11:02.210Z`), and the reading side puts `timestamp_subsec_nanos()` into the
/// `SystemTime`. If the writing-back side crushes it to 0, **the very contract that a rename does
/// not change the date-time** shaves off the sub-second part — with a single F2, `...06.210Z`
/// becomes `...06Z`, and a difference appears in a backup / sync that compares date-times strictly.
///
/// The fractional part of the fixture is a **value that cannot be recovered by rounding**. With a
/// value like `.500Z`, a mix-up of truncation / rounding could coincidentally match.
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

/// **The rename itself goes through** even when the current modified time cannot be read (#1845).
///
/// Showing "the name cannot be changed" on the grounds that the date-time cannot be aligned would
/// be misplaced. At the same time, it **is not filled with the current time** — filling it would
/// look as if the date-times were aligned while in fact only the rename time had been written.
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

/// **A move into the same folder does not delete the copy source** (#1153).
///
/// A flat-id kind cannot derive `src.parent()`, so the UI-side no-op guard is passed through. The
/// item of the same name found at the destination is the move source itself, so even if overwrite
/// is chosen it must not proceed to deletion. Google Drive's deletion, whether permanent (`DELETE`)
/// or sent to the trash (`PATCH`), would make the user lose the actual item if it proceeded.
#[test]
fn move_items_into_same_folder_never_deletes_the_source() {
    let mut server = Server::new();
    // The name-filter search returns the move source itself (id 10) = a move into the same folder.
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
    // It must not delete even with a delegate that chooses "overwrite".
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

// ─── Server-side search (#1301) ───────────────────────────────────────────────

/// **Google Drive does not take on server-side search** (`search://` stays on the recursive scan).
///
/// Two points are settled by measurement:
///
/// 1. `q` has no way to write a limit to the subtree (`'{id}' in parents` covers only the direct
///    children).
/// 2. **Even from the root, it spreads outside the base.** The default `user` corpus of
///    `files.list` also includes shared items that are not in My Drive (Shared with me), and its
///    range disagrees with the normal enumeration and the recursive scan (`'root' in parents`). As
///    for narrowing, `sharedWithMe = false` gives 400, and `'me' in owners` does not exactly match
///    "under My Drive".
///
/// An implementation that "takes on only from the root" was once put in and a shared file appeared
/// in the results, so this pins that **the declaration has not come back**. If this becomes true,
/// it reverts to a search that is fast but returns things outside the base.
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
                "base={base} query={query:?} should not be taken on"
            );
        }
    }
}

/// The string literal of `q` sets the backslashes aside first and then handles the quotes. In the
/// reverse order, the backslash added for the quote would itself be escaped once more and become
/// `\\'`, the literal would close, and the query would break.
///
/// Search is no longer taken on, but this function continues to be used by the listing
/// (`'{id}' in parents`).
#[test]
fn drive_literals_escape_backslashes_before_quotes() {
    use provider::escape_drive_literal;
    assert_eq!(escape_drive_literal("it's"), r"it\'s");
    assert_eq!(escape_drive_literal(r"a\b"), r"a\\b");
    // The case with both is the real one. `a\'b` is correct, and with `a\\'b` the literal closes.
    assert_eq!(escape_drive_literal(r"a\'b"), r"a\\\'b");
}

// ─── Shortcuts (#1869) ────────────────────────────────────────────────────────
//
// A Drive shortcut (`application/vnd.google-apps.shortcut`) is an item that has **neither body
// bytes nor children**, and `shortcutDetails` points to the target. Identity stays with the
// shortcut itself (rename, delete and move act on the shortcut), while **only the kind and
// traversal** are shifted to the target.
//
// The JSON here is the spelling the mock returns, so **it is no grounds for the real API returning
// this shape** (#1778). Confirmation with a real account is done in the in-app verification of the
// Issue.

/// The JSON body of a shortcut. When `target_mime` is `None` it is the form for when **the target
/// cannot be followed** (deleted / no permission) — Drive drops the whole field.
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

/// The one round trip (`files.get`) that checks whether something is a shortcut. Returns `body`.
///
/// **It pins by the URL that `shortcutDetails` is requested in `fields`.** The mock returns the
/// JSON it wrote itself, so the target rides on the body even if it was not requested — a mutation
/// that drops the spelling passes unnoticed in a test that looks only at the response side (#1778).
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

/// **A shortcut to a folder is listed as a folder** (#1869).
///
/// The kind is decided not by `mimeType` (= `…apps.shortcut`) but by
/// `shortcutDetails.targetMimeType`. If this is not fixed, it looks like a file in the listing and
/// cannot be descended into even when opened.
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
    // **Identity is the shortcut itself** — if rename, delete and move acted on the target, the
    // actual item would vanish when the user thought they deleted the shortcut.
    assert_eq!(items[0].path, PathBuf::from("gdrive://SC1"));
}

/// A shortcut to a file stays a file. This binds, as a pair with the folder side, that taking the
/// kind from the target does not mean "make everything a folder".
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

/// **A shortcut whose target cannot be followed is listed as a file** (#1869).
///
/// When the target is deleted or there is no permission, `targetMimeType` is dropped along with the
/// whole field, so the kind goes back to its own mime (= shortcut). If it were pushed to a folder
/// here, opening it would show an empty folder — it looks like an "empty folder" rather than a
/// "broken link", so the symptom is worse.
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

/// **Descending under a shortcut to a folder lists the target's children** (#1869).
///
/// A `q` with the shortcut's id as the parent returns 200 + an empty list (it is not an error), so
/// only when it is empty is one request made to check, and if it is a shortcut the enumeration is
/// retried on the target. **The crux is putting `.expect(1)` on the target's enumeration** — an
/// implementation that does not retry returns an "empty folder" and passes unnoticed.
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

/// A truly empty folder is returned **still empty** after paying the one round trip of the check.
///
/// `.expect(0)` is put on the retry enumeration — an implementation that retries even for a parent
/// that is not a shortcut would be green with `list_page_follows_a_folder_shortcut_to_its_target`
/// above alone.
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
    // An implementation that retries with a different parent fires a URL the mock does not have,
    // gets 501 and fails with `Err`. An implementation that retries with the same parent is caught
    // by the `empty.assert()` (`expect(1)`) below.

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

/// **Not a single round trip is added for a folder that has contents** (#1869).
///
/// An implementation that fires the check unconditionally — the "look up whether it is a shortcut
/// first" shape — adds one round trip to every normal listing. The `.expect(0)` is there to fail
/// that shape.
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

/// The check is not made even when a continuation page (where `cursor` is present) is empty
/// (#1869).
///
/// The fact that a continuation token was returned already establishes that the 1st page was not
/// empty = it is not a shortcut. If this is overlooked, the check is added **at the last round trip
/// of every paging run**.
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

/// **A shortcut to a file reads the target's body** (#1869).
///
/// `alt=media` on the shortcut's id fails because it has no body. Only on failure the target is
/// looked up and downloaded again just once.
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

/// If it is not a shortcut, **the first failure is returned as it is** (#1869).
///
/// If it were swapped for a different error on the grounds that the target could not be looked up,
/// the diagnosis for when an ordinary file cannot be read would vanish.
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
    // `Box<dyn Read + Send>` has no `Debug`, so `expect_err` cannot be used.
    let Err(err) = provider.open_read(&http!(client, url), Path::new("gdrive://X9")) else {
        panic!("a plain unreadable file should stay an error");
    };

    match err {
        AppError::GoogleDriveError(msg) => {
            assert!(
                msg.to_string().contains("insufficientPermissions"),
                "the first failure did not remain: {msg}"
            );
        }
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// **The check is not fired for a file that could be read** (#1869). Zero round trips is pinned with
/// `.expect(0)`.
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

/// **No retry on a response that points to itself** (#1869).
///
/// Drive should never return this, but if it were let through, it would look up again with the same
/// id and get the same empty page — one wasted round trip. The `.expect(1)` of the enumeration
/// counts that round trip.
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

/// **The copy stops at a "shortcut to that very folder" inside a folder** (#1869).
///
/// If the kind is taken from the target, a shortcut gets `is_dir()` true and the
/// hierarchy-reproducing copy descends into it — if the target is an ancestor, **it keeps creating
/// folders in Drive without end**. `ctx.reproduced` (#1844) looks only at the containers this
/// operation created, so it matches not one entry of **a cycle that existed from the start**.
///
/// **The crux is putting `.expect(1)` on the container creation** — an implementation that does not
/// stop calls it many times. The container for the cycle's entry (the shortcut) is left created, so
/// that one is a single call.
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
    // The contents of the source: one shortcut that points to itself (id=10).
    // **It is fetched twice** — the 1st time as the enumeration of the source, the 2nd time as the
    // enumeration of the shortcut's target.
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
    // Descending into the shortcut gives empty → check → enumeration of the target (= 10). The same
    // contents come back.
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

/// **The 2nd page under a shortcut is also fetched with the target's id** (#1869).
///
/// The `pageToken` is tied to the target's `q`, so if the continuation request rebuilt `q` from the
/// shortcut's own id, the token and the query would disagree. It shows up only when the target's
/// children exceed `pageSize` (1,000), so it never appears in a test that fits in one page.
///
/// `.expect(1)` is put on the enumeration of the 2nd page and `.expect(1)` on the check
/// (`files.get`) — an implementation that checks once more on the continuation adds round trips,
/// and an implementation that builds with the shortcut id does not hit this mock and fails with
/// 501.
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
    let cursor = cursor.expect("the target has a continuation, so a cursor should be returned");

    // The common layer calls again with **the same parent path** (the shortcut) and the cursor.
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

/// **The cycle guard does not skip sibling branches** (#1869).
///
/// If the note were "every place descended into at least once in this operation", then when under A
/// there are Z (with Y further below) and a shortcut to Z, by the time the shortcut side is
/// descended Y is already on the note and **the contents would be missing entirely** — and since
/// the skipped result is not an error, it silently vanishes.
///
/// The crux is putting `.expect(2)` on the creation of Y's container (under Z' and under SC').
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
    // Under A: Z (id=20) and a shortcut pointing to Z (id=SC1).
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
    // The contents of Z: Y (id=30). It is fetched **twice**, via Z and via the shortcut.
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
    // Y is empty, so the check runs (it is not a shortcut).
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
    // **Two containers of Y are made** — under Z' (201) and under SC' (202).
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

// ─── Export of native formats (#1874) ─────────────────────────────────────────

/// The mock for `export`. **It pins `mimeType` by the URL** — the mock returns the body it wrote
/// itself, so a test that does not look at the requested format lets through the mutation "pptx is
/// returned although docx was asked for".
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

/// Escapes the characters that are special in a regular expression (the ones that appear in the
/// spelling of `mimeType` are `.` `+` `-`).
fn regex_lite_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let esc = matches!(c, '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '$' | '^');
            esc.then_some('\\').into_iter().chain(std::iter::once(c))
        })
        .collect()
}

/// **An export is fired in the format for each kind and reports its actual byte count** (#1874).
///
/// **The current value of the cell that the FS holds takes effect on the plan** (#1885).
///
/// The crux of the design is here — precisely because the FS keeps holding the
/// [`ExportFormatCell`] it received at construction and `export_plan` **reads it every time it is
/// called**, the two routes, copy and external D&D, follow a settings change simultaneously. An
/// implementation that copies the value at construction and freezes it looks right just after
/// startup, but a settings change never arrives.
///
/// **Both** the name and the `mimeType` are looked at. With only one of them, an implementation
/// that fires docx although the extension is `.pdf` (or the reverse) would pass unnoticed. There is
/// no round trip (`export_plan` is a pure mapping).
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

    let plan = fs
        .export_plan("メモ", subkind)
        .expect("a plan must be made");
    assert_eq!(
        plan.file_name, "メモ.docx",
        "the default is the fixed value of #1874"
    );

    cell.set(GoogleExportFormats {
        document: DocumentFormat::Pdf,
        ..GoogleExportFormats::default()
    });

    let plan = fs
        .export_plan("メモ", subkind)
        .expect("a plan must be made");
    assert_eq!(
        plan.file_name, "メモ.pdf",
        "the change must reach the live FS"
    );
    assert_eq!(
        plan.mime_type, "application/pdf",
        "the format to fire must change too"
    );
}

/// The 6 kinds are covered by one test to pin, **in a form that passes through the FS boundary**
/// too, that the spelling of `mimeType` and the extension come from the same table
/// (`domain::google_export`). The tests on the pure-function side look at the table itself, but a
/// mutation that drops a spelling while assembling the URL is not caught there.
///
/// **The success route has just one round trip.** Both the shortcut lookup (#1869) and the fetch of
/// the name (PR#1876) happen "only on failure", so an implementation that fires them even on
/// success fails on `expect(0)`.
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
    ] {
        let mut server = Server::new();
        let body = "exported bytes";
        let m = gd_export(&mut server, "DOC", mime, body);
        // On success, not a single lookup is fired.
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
            .open_export(
                &http!(client, url),
                Path::new("gdrive://DOC"),
                &plan,
                &|| false,
                &dummy_fresh_token(),
            )
            .unwrap_or_else(|e| panic!("the export of {kind:?} should succeed: {e:?}"));

        let mut buf = String::new();
        reader
            .read_to_string(&mut buf)
            .expect("read should succeed");
        assert_eq!(buf, body, "body of {kind:?}");
        assert_eq!(
            size,
            Some(body.len() as u64),
            "{kind:?}: must return the actual byte count the response reported (not the size of the listing)"
        );
        m.assert();
        probe.assert();
    }
}

/// **Without a `Content-Length`, `None`.** It is not filled with a guessed value (#1874).
///
/// Even if some format comes back with chunked transfer, the caller can carry it as "total unknown"
/// (progress becomes a notification without bytes, and the upload fixes the end with `is_last`).
/// If this were filled with the `size` of the listing, the denominator would be off by about 119
/// times for a Drive native format.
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
        .open_export(
            &http!(client, url),
            Path::new("gdrive://DOC"),
            &plan,
            &|| false,
            &dummy_fresh_token(),
        )
        .expect("it must open even with chunked transfer");

    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");
    assert_eq!(buf, "chunked bytes");
    assert_eq!(
        size, None,
        "a length that was not reported must not be filled in"
    );
}

/// **Exceeding 10 MB falls to a dedicated error** (#1874).
///
/// It is the same 403 as `fileNotDownloadable` (#1868), but the user's next move differs — that one
/// is a "kind that cannot be taken out" and does not change however many times it is tried, whereas
/// this one can be downloaded from the browser. Leaving it as raw JSON would reopen the hole that
/// #1868 closed, "making a 403 read as fixable by signing in again".
///
/// The name is taken from the one round trip made on failure (it is not fired on the success
/// route).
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
        .open_export(
            &http!(client, url),
            Path::new("gdrive://BIG"),
            &plan,
            &|| false,
            &dummy_fresh_token(),
        )
        .err()
        .expect("exceeding the limit should be Err");

    match err {
        AppError::GoogleDriveExportTooLarge(name) => assert_eq!(
            name.as_deref(),
            Some("大きな資料"),
            "the name must be carried so that it is clear which item to download in the browser"
        ),
        other => panic!("expected GoogleDriveExportTooLarge, got {other:?}"),
    }
    export.assert();
    probe.assert();
}

/// **A shortcut is retried with the target's id** (#1874 / the same shape as #1869).
///
/// The format and the destination name are already decided by the target's kind
/// (`effective_mime`), so only the id is looked up again. Without the retry, the export would fail
/// only when a shortcut is grabbed in Drive.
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
        .open_export(
            &http!(client, url),
            Path::new("gdrive://SHORT"),
            &plan,
            &|| false,
            &dummy_fresh_token(),
        )
        .expect("it must open by retrying on the target");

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

/// **The plan comes from the subkind that the listing carried. Not a single round trip is added**
/// (#1874).
///
/// `gdrive://{id}` is an opaque id that does not contain the mime, so an implementation that fires
/// `files.get` here would add a round trip **even for each ordinary file that is not a target of
/// conversion**. That it can be called without preparing any server at all is the proof that there
/// is no such round trip.
#[test]
fn export_plan_comes_from_the_listing_without_a_round_trip() {
    let provider = GoogleDriveProvider::create();

    let plan = provider
        .export_plan(
            "メモ",
            Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
        )
        .expect("a native format must have a plan");
    assert_eq!(plan.file_name, "メモ.docx");
    assert_eq!(
        plan.mime_type,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );

    assert!(
        provider.export_plan("photo.jpg", None).is_none(),
        "an ordinary file is carried as it is (it has no plan)"
    );
    assert!(
        provider
            .export_plan("bookmark", Some(ItemSubkind::Bookmark))
            .is_none(),
        "it must not fall to a conversion for a subkind that cannot exist in Drive"
    );
}

/// **The listing puts a subkind on native formats and on nothing else** (#1874).
///
/// If this fails, no plan is made and it stays stopped by the diagnosis of #1868 in `open_read`
/// (= "not fixed" from the user's point of view). Conversely, if it is put on an ordinary file,
/// something that could be carried is diverted to `export`.
///
/// **A shortcut gets the target's kind** (`effective_mime`). If the target is a Google Sheet, both
/// the export format and the destination name are decided by that.
#[tokio::test]
async fn list_page_marks_google_native_items_with_their_subkind() {
    let mut server = Server::new_async().await;
    let shortcut = gd_shortcut(
        "SC",
        "近道",
        "TARGET",
        Some("application/vnd.google-apps.spreadsheet"),
    );
    let form_shortcut = gd_shortcut(
        "SC2",
        "フォームへの近道",
        "TARGET2",
        Some("application/vnd.google-apps.form"),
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
                {shortcut},
                {form_shortcut}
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
            // A native format that cannot be exported still stops at the diagnosis of #1868, but
            // carries its kind so the listing can show the icon (#3066).
            (
                "アンケート",
                Some(ItemSubkind::GoogleApp(GoogleAppKind::Form))
            ),
            ("写真.jpg", None),
            ("フォルダー", None),
            (
                "近道",
                Some(ItemSubkind::GoogleNative(GoogleNativeKind::Spreadsheet))
            ),
            (
                "フォームへの近道",
                Some(ItemSubkind::GoogleApp(GoogleAppKind::Form))
            ),
        ]
    );
}

/// Even with the same name it creates a new item with a different id and leaves the existing one
/// unchanged (measurement 2026-10-13), so it declares exclusive creation as being on the (b) side
/// of the contract (#2627).
#[test]
fn google_drive_declares_exclusive_create() {
    assert!(GoogleDriveProvider::create().supports_exclusive_create());
}

// ─── Timeouts of the cloud clients (#3184) ────────────────────────────────────

use crate::infrastructure::http_client::test_servers::Reply;
use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};

/// A reply that arrives later than the shortened idle limit (1 s) of these tests.
fn slow_reply(status: u16, body: &str) -> Reply {
    Reply::After {
        delay: std::time::Duration::from_secs(2),
        status,
        body: body.to_string(),
    }
}

/// A listing on an endpoint that never answers must fail by the client's own idle limit (1 s
/// here) instead of waiting forever. The call is guarded, so a client without a timeout fails
/// the test by the guard rather than hanging it.
#[test]
fn rest_listing_on_a_silent_endpoint_fails_within_the_idle_timeout() {
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        crate::domain::file_system::collect_directory(&fs, Path::new("gdrive://root")).is_err()
    });
    assert!(
        result,
        "Google Drive: a listing on a silent endpoint should fail"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "Google Drive: it should fail by the idle limit, took {elapsed:?}"
    );
}

/// An upload whose answer arrives later than the idle limit must still succeed: the upload
/// client has no `read_timeout`, and the request carries its own deadline from the body length.
/// With the listing client (`read_timeout` 1 s) the reply at 2 s would be cut off.
#[test]
fn google_drive_upload_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, r#"{}"#));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let mut writer = fs
            .open_write(Path::new("gdrive://F1"), Some(5), None, None)
            .map_err(|e| e.to_string())?;
        writer.write_all(b"hello").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("Google Drive simple PATCH: the slow reply should be waited for");
}

// ─── The download route of Google Vids (#3079) ───────────────────────────────

/// A wait short enough for tests: polls every few milliseconds, gives up after `deadline_ms`.
fn quick_wait(deadline_ms: u64) -> super::reader::DownloadWait {
    use std::time::Duration;
    super::reader::DownloadWait {
        first_interval: Duration::from_millis(5),
        max_interval: Duration::from_millis(10),
        deadline: Duration::from_millis(deadline_ms),
        tick: Duration::from_millis(1),
    }
}

/// A cancellation that follows from something the test observed, so that a test cannot pass
/// without reaching the step it is about (#3268). Counting the calls of `cancelled` instead lets
/// the count run out in an earlier step.
#[derive(Clone, Default)]
struct CancelOnEvent {
    due: std::sync::Arc<std::sync::OnceLock<std::time::Instant>>,
    seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CancelOnEvent {
    /// The awaited step was reached; the first call counts.
    fn fire(&self) {
        self.due.get_or_init(std::time::Instant::now);
    }

    fn is_due(&self) -> bool {
        let due = self.due.get().is_some();
        if due {
            self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        due
    }

    /// How many times the call was told that it is cancelled. A call that ends at the first time
    /// asks no more; one that goes on into another wait asks again, even if what it started there
    /// was dropped before it reached a server.
    fn times_seen(&self) -> usize {
        self.seen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The time since the cancellation became due; panics if the step was never reached.
    fn elapsed(&self) -> std::time::Duration {
        self.due
            .get()
            .expect("the step that cancels was never reached")
            .elapsed()
    }
}

/// What [`StallingServer`] answers to one request.
enum StallingAnswer {
    /// The whole answer at once.
    Now(u16, &'static str),
    /// The headers at once, the body 3 s later.
    StalledBody(&'static str),
}

/// A server for a test that abandons a stalled body. Dropping it closes the listener and every
/// connection.
///
/// mockito is not usable here (#3268): it serves each server on one thread and, when a connection
/// with a chunked body is dropped, joins the thread that writes the body there. The server then
/// stands still until the body closure returns, and the pool hands it to another test meanwhile.
struct StallingServer {
    url: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _runtime: tokio::runtime::Runtime,
}

impl StallingServer {
    /// `answer` is given `METHOD target` of a request; `stalled` fires when a stalled body begins.
    fn start(
        stalled: CancelOnEvent,
        answer: impl Fn(&str) -> StallingAnswer + Send + Sync + 'static,
    ) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime for the stalling server");
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .expect("bind a local listener");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let answer = std::sync::Arc::new(answer);
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, answer, stalled) = (seen.clone(), answer.clone(), stalled.clone());
                tokio::spawn(async move {
                    let _ = Self::serve(stream, &seen, &*answer, &stalled).await;
                });
            }
        });
        Self {
            url,
            requests,
            _runtime: runtime,
        }
    }

    /// Reads one request without a body, answers it and closes the connection.
    async fn serve(
        mut stream: tokio::net::TcpStream,
        seen: &std::sync::Mutex<Vec<String>>,
        answer: &(impl Fn(&str) -> StallingAnswer + Send + Sync),
        stalled: &CancelOnEvent,
    ) -> std::io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut head = Vec::new();
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            if stream.read_buf(&mut head).await? == 0 {
                return Ok(());
            }
        }
        let head = String::from_utf8_lossy(&head);
        let request = head
            .lines()
            .next()
            .and_then(|line| line.strip_suffix(" HTTP/1.1"))
            .unwrap_or_default()
            .to_string();
        seen.lock().unwrap().push(request.clone());
        let (status, body, stalls) = match answer(&request) {
            StallingAnswer::Now(status, body) => (status, body, false),
            StallingAnswer::StalledBody(body) => (200, body, true),
        };
        let headers = format!(
            "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await?;
        if stalls {
            stalled.fire();
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        stream.write_all(body.as_bytes()).await
    }

    /// The requests received so far, as `METHOD target`.
    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// `POST /files/{id}/download?mimeType=video/mp4` with an explicit `Content-Length: 0` (reqwest
/// sends none for an empty body, and Google answers 411 without it).
fn gd_download_start(server: &mut Server, id: &str, body: &str) -> mockito::Mock {
    server
        .mock(
            "POST",
            Matcher::Regex(format!(r"^/files/{id}/download\?mimeType=video%2Fmp4$")),
        )
        .match_header("content-length", "0")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(body)
        .expect(1)
        .create()
}

/// A token source that always answers `dummy_token` (the token the `http!` macro carries).
fn dummy_fresh_token() -> crate::infrastructure::rest_cloud_filesystem::FreshToken {
    std::sync::Arc::new(|| Ok("dummy_token".to_string()))
}

fn vids_plan() -> crate::domain::file_system::ExportPlan {
    GoogleNativeKind::Vids.plan("記録", GoogleExportFormats::default())
}

/// Opens `gdrive://VID` along the Vids plan, with `dummy_token` as every fresh token.
fn open_vids(
    http: &CloudHttp<'_>,
    cancelled: &dyn Fn() -> bool,
    timing: &super::reader::DownloadWait,
) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
    super::reader::open_export_with(
        http,
        Path::new("gdrive://VID"),
        &vids_plan(),
        &super::reader::Waiting {
            cancelled,
            fresh_token: &dummy_fresh_token(),
            timing,
            started: std::time::Instant::now(),
        },
    )
}

/// **A Vids copy starts the download operation, polls it until done and reads the MP4 from the
/// `downloadUri`** (#3079). `files.export` must not be fired at all — Drive answers 403 to it for
/// Vids, which is the defect this route exists for.
#[test]
fn vids_download_polls_the_operation_then_reads_the_download_uri() {
    use std::io::Read;

    let mut server = Server::new();
    let url = server.url();
    let start = gd_download_start(&mut server, "VID", r#"{"name":"operations/OP1"}"#);
    let poll = server
        .mock("GET", "/operations/OP1")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{"name":"operations/OP1","done":true,"response":{{"@type":"type.googleapis.com/google.apps.drive.v3.DownloadFileResponse","downloadUri":"{url}/dl/VID","partialDownloadAllowed":false}}}}"#
        ))
        .expect(1)
        .create();
    let body = "\0\0\0\x18ftypmp42 video bytes";
    let content = server
        .mock("GET", "/dl/VID")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(body)
        .expect(1)
        .create();
    let export = server
        .mock("GET", Matcher::Regex(r"^/files/VID/export".to_string()))
        .expect(0)
        .create();

    let client = client();
    let (mut reader, size) = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .expect("the download route should succeed");

    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");
    assert_eq!(buf, body);
    assert_eq!(
        size,
        Some(body.len() as u64),
        "the length of the downloadUri response"
    );
    start.assert();
    poll.assert();
    content.assert();
    export.assert();
}

/// **An operation already done in the first answer is not polled** (#3079). Polling a finished
/// operation is documented to risk a 403, and it would be a wasted round trip anyway.
#[test]
fn vids_download_done_in_the_first_answer_is_not_polled() {
    use std::io::Read;

    let mut server = Server::new();
    let url = server.url();
    let start = gd_download_start(
        &mut server,
        "VID",
        &format!(
            r#"{{"name":"operations/OP1","done":true,"response":{{"downloadUri":"{url}/dl/VID"}}}}"#
        ),
    );
    let poll = server
        .mock("GET", Matcher::Regex(r"^/operations/".to_string()))
        .expect(0)
        .create();
    let content = server
        .mock("GET", "/dl/VID")
        .with_status(200)
        .with_body("mp4")
        .expect(1)
        .create();

    let client = client();
    let (mut reader, _) = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .expect("the download route should succeed");
    let mut buf = String::new();
    reader.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "mp4");
    start.assert();
    poll.assert();
    content.assert();
}

/// **A failed operation is reported, and nothing more is fetched** (#3079). The failure is the
/// answer for this item, so no shortcut lookup is fired either.
#[test]
fn vids_download_reports_a_failed_operation() {
    let mut server = Server::new();
    let url = server.url();
    let _start = gd_download_start(
        &mut server,
        "VID",
        r#"{"name":"operations/OP1","done":true,"error":{"code":13,"message":"render failed"}}"#,
    );
    let probe = server
        .mock("GET", Matcher::Regex(r"^/files/VID\?fields=".to_string()))
        .expect(0)
        .create();

    let client = client();
    let err = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .err()
        .expect("a failed operation should be Err");
    match err {
        AppError::GoogleDriveError(detail) => assert!(
            format!("{detail:?}").contains("render failed"),
            "the server's reason must reach the message: {detail:?}"
        ),
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
    probe.assert();
}

/// **A cancellation during the pause before a poll stops the wait** (#3079): nothing more is sent.
///
/// The tick is longer than the test, so the waits for an answer never ask `cancelled`; the pause
/// (10 s) is the first to ask it after the start was answered. If the pause did not, the call
/// would return only after it.
#[test]
fn vids_download_stops_when_cancelled() {
    use std::time::Duration;

    let mut server = Server::new();
    let url = server.url();
    let cancel = CancelOnEvent::default();
    let reached = cancel.clone();
    let start = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/VID/download\?mimeType=video%2Fmp4$".to_string()),
        )
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body_from_request(move |_| {
            reached.fire();
            br#"{"name":"operations/OP1","done":false}"#.to_vec()
        })
        .expect(1)
        .create();
    let poll = server
        .mock("GET", Matcher::Regex(r"^/operations/".to_string()))
        .expect(0)
        .create();
    let content = server
        .mock("GET", Matcher::Regex(r"^/dl/".to_string()))
        .expect(0)
        .create();

    let timing = super::reader::DownloadWait {
        first_interval: Duration::from_secs(10),
        max_interval: Duration::from_secs(10),
        deadline: Duration::from_secs(60),
        tick: Duration::from_secs(60),
    };
    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, url), &cancelled, &timing)
        .err()
        .expect("a cancelled wait should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < Duration::from_secs(5),
        "the cancellation must cut the pause short ({:?})",
        cancel.elapsed()
    );
    start.assert();
    poll.assert();
    content.assert();
}

/// **An operation that never finishes gives up at the deadline** (#3079). The external D&D cannot
/// cancel, so without a deadline its drop target would wait forever.
#[test]
fn vids_download_gives_up_after_the_deadline() {
    let mut server = Server::new();
    let url = server.url();
    let _start = gd_download_start(&mut server, "VID", r#"{"name":"operations/OP1"}"#);
    let _poll = server
        .mock("GET", "/operations/OP1")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"name":"operations/OP1","done":false}"#)
        .expect_at_least(1)
        .create();

    let client = client();
    let err = open_vids(&http!(client, url), &|| false, &quick_wait(100))
        .err()
        .expect("an overdue operation should be Err");
    match err {
        AppError::GoogleDriveError(detail) => assert!(
            format!("{detail:?}").contains("not done"),
            "the message must say the operation did not finish: {detail:?}"
        ),
        other => panic!("expected GoogleDriveError, got {other:?}"),
    }
}

/// **A refused start (a Vids file the user may not download) carries the item's name**, as the
/// export route does (#1868 / #3079): the first request failed, so the one lookup is fired.
#[test]
fn vids_download_refused_at_the_start_carries_the_name() {
    let mut server = Server::new();
    let url = server.url();
    let _start = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/VID/download\?mimeType=".to_string()),
        )
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .expect(1)
        .create();
    let probe = gd_shortcut_probe(
        &mut server,
        "VID",
        r#"{"id":"VID","name":"記録","mimeType":"application/vnd.google-apps.vid"}"#,
    );

    let client = client();
    let err = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .err()
        .expect("a refused start should be Err");
    match err {
        AppError::GoogleDriveNotDownloadable(name) => {
            assert_eq!(name.as_deref(), Some("記録"))
        }
        other => panic!("expected GoogleDriveNotDownloadable, got {other:?}"),
    }
    probe.assert();
}

/// **The polls and the `downloadUri` take a fresh token** (#3079 self-review). The wait can run
/// for longer than the token of `http` still lives (refresh margin 10 min, deadline 15 min); a
/// route that reused it would fail with 401 after minutes of waiting.
#[test]
fn vids_download_polls_with_a_fresh_token() {
    use std::io::Read;

    let mut server = Server::new();
    let url = server.url();
    // Every request takes the next token the source hands out (PR#3189 review P3): a request
    // that reused an earlier token would miss its mock.
    let start = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/VID/download\?mimeType=video%2Fmp4$".to_string()),
        )
        .match_header("authorization", "Bearer token-1")
        .match_header("content-length", "0")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"name":"operations/OP1"}"#)
        .expect(1)
        .create();
    let poll = server
        .mock("GET", "/operations/OP1")
        .match_header("authorization", "Bearer token-2")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{"name":"operations/OP1","done":true,"response":{{"downloadUri":"{url}/dl/VID"}}}}"#
        ))
        .expect(1)
        .create();
    let content = server
        .mock("GET", "/dl/VID")
        .match_header("authorization", "Bearer token-3")
        .with_status(200)
        .with_body("mp4")
        .expect(1)
        .create();

    let issued = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = issued.clone();
    let tokens: crate::infrastructure::rest_cloud_filesystem::FreshToken =
        std::sync::Arc::new(move || {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Ok(format!("token-{n}"))
        });
    let client = client();
    let (mut reader, _) = super::reader::open_export_with(
        &http!(client, url),
        Path::new("gdrive://VID"),
        &vids_plan(),
        &super::reader::Waiting {
            cancelled: &|| false,
            fresh_token: &tokens,
            timing: &quick_wait(5_000),
            started: std::time::Instant::now(),
        },
    )
    .expect("the download route should succeed");
    let mut buf = String::new();
    reader.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "mp4");
    start.assert();
    poll.assert();
    content.assert();
    assert_eq!(
        issued.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "one token per request: the start, the poll and the downloadUri"
    );
}

/// **The poll URL takes the id after the last `operations/`** (#3079 self-review). Drive
/// documents `name` only as *ending in* `operations/{id}`; a bare id, a prefixed name and a
/// name with a longer path in front must all poll the same resource.
#[test]
fn vids_download_polls_the_same_resource_for_every_name_form() {
    for name in ["OP1", "operations/OP1", "files/VID/operations/OP1"] {
        let mut server = Server::new();
        let url = server.url();
        let _start = gd_download_start(&mut server, "VID", &format!(r#"{{"name":"{name}"}}"#));
        let poll = server
            .mock("GET", "/operations/OP1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                r#"{{"name":"{name}","done":true,"response":{{"downloadUri":"{url}/dl/VID"}}}}"#
            ))
            .expect(1)
            .create();
        let _content = server
            .mock("GET", "/dl/VID")
            .with_status(200)
            .with_body("mp4")
            .create();

        let client = client();
        open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
            .unwrap_or_else(|e| panic!("{name}: the download route should succeed: {e:?}"));
        poll.assert();
    }
}

/// **A shortcut to a Vids file is retried on its target when the start is refused** (#3079), as
/// the export route does (#1869): the listing gives the shortcut the target's kind, so its own
/// id reaches `files.download` first.
#[test]
fn vids_download_retries_a_shortcut_with_its_target_id() {
    use std::io::Read;

    let mut server = Server::new();
    let url = server.url();
    let first = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/VID/download\?mimeType=".to_string()),
        )
        .with_status(403)
        .with_body(r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#)
        .expect(1)
        .create();
    let probe = gd_shortcut_probe(
        &mut server,
        "VID",
        &gd_shortcut(
            "VID",
            "近道",
            "TARGET",
            Some("application/vnd.google-apps.vid"),
        ),
    );
    let retry = gd_download_start(
        &mut server,
        "TARGET",
        &format!(
            r#"{{"name":"operations/OP2","done":true,"response":{{"downloadUri":"{url}/dl/TARGET"}}}}"#
        ),
    );
    let content = server
        .mock("GET", "/dl/TARGET")
        .with_status(200)
        .with_body("target mp4")
        .expect(1)
        .create();

    let client = client();
    let (mut reader, _) = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .expect("it must open by retrying on the target");
    let mut buf = String::new();
    reader.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "target mp4");
    first.assert();
    probe.assert();
    retry.assert();
    content.assert();
}

/// **`"done": null` is "not done", not a broken answer** (PR#3189 review P2). Drive's guide
/// shows it in a first answer; reading `done` as a plain `bool` failed the copy without a single
/// poll.
#[test]
fn vids_download_treats_a_null_done_as_not_done() {
    use std::io::Read;

    let mut server = Server::new();
    let url = server.url();
    let _start = gd_download_start(
        &mut server,
        "VID",
        r#"{"name":"operations/OP1","done":null}"#,
    );
    let poll = server
        .mock("GET", "/operations/OP1")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(format!(
            r#"{{"name":"operations/OP1","done":true,"response":{{"downloadUri":"{url}/dl/VID"}}}}"#
        ))
        .expect(1)
        .create();
    let _content = server
        .mock("GET", "/dl/VID")
        .with_status(200)
        .with_body("mp4")
        .create();

    let client = client();
    let (mut reader, _) = open_vids(&http!(client, url), &|| false, &quick_wait(5_000))
        .expect("a null `done` must be polled, not rejected");
    let mut buf = String::new();
    reader.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "mp4");
    poll.assert();
}

/// **A cancellation reaches a request whose answer has stalled** (PR#3189 review P2). The
/// shared client has no request timeout, so a wait that only looked at the cancellation between
/// polls would sit in the stalled read; here the body of the first answer takes 3 s, and the
/// cancellation must end the call long before that.
#[test]
fn vids_download_cancels_a_stalled_request() {
    let cancel = CancelOnEvent::default();
    let server = StallingServer::start(cancel.clone(), |request| match request {
        "POST /files/VID/download?mimeType=video%2Fmp4" => {
            StallingAnswer::StalledBody(r#"{"name":"operations/OP1","done":false}"#)
        }
        _ => StallingAnswer::Now(404, "{}"),
    });
    let url = server.url.clone();

    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, url), &cancelled, &quick_wait(60_000))
        .err()
        .expect("a cancelled request should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < std::time::Duration::from_secs(2),
        "the cancellation must not wait for the stalled answer ({:?})",
        cancel.elapsed()
    );
    // Cancelling the start is the answer for the item, not a reason to look for a shortcut.
    assert_eq!(cancel.times_seen(), 1, "the call went on after the stop");
    assert_eq!(
        server.requests(),
        ["POST /files/VID/download?mimeType=video%2Fmp4"]
    );
}

/// **A start whose answer fails once a cancellation is due is stopped, not refused** (#3268): the
/// same boundary as the timeout test below, reached by an event instead of a time. The tick is
/// longer than the test, so only the failed answer can find the cancellation.
#[test]
fn vids_download_start_failing_after_a_cancellation_is_not_a_refusal() {
    use std::time::Duration;

    let cancel = CancelOnEvent::default();
    let reached = cancel.clone();
    let server = StallingServer::start(CancelOnEvent::default(), move |request| {
        if request.starts_with("POST ") {
            reached.fire();
        }
        StallingAnswer::Now(
            403,
            r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#,
        )
    });
    let url = server.url.clone();

    let timing = super::reader::DownloadWait {
        first_interval: Duration::from_millis(5),
        max_interval: Duration::from_millis(10),
        deadline: Duration::from_secs(60),
        tick: Duration::from_secs(60),
    };
    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, url), &cancelled, &timing)
        .err()
        .expect("a start that failed after the cancellation should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert_eq!(
        server.requests(),
        ["POST /files/VID/download?mimeType=video%2Fmp4"]
    );
}

/// **A start that ends by its own request timeout is the deadline, not a refused start**
/// (PR#3189 review P2). The tick is longer than the deadline here, so the request's timeout
/// answers before the wait looks at the deadline; reading that failure as a refused start sent
/// the caller to the shortcut lookup, which then ran without any bound.
#[test]
fn vids_download_start_timing_out_is_the_deadline_not_a_refusal() {
    use std::time::Duration;

    let server = StallingServer::start(CancelOnEvent::default(), |request| match request {
        "POST /files/VID/download?mimeType=video%2Fmp4" => {
            StallingAnswer::StalledBody(r#"{"name":"operations/OP1","done":false}"#)
        }
        _ => StallingAnswer::Now(404, "{}"),
    });
    let url = server.url.clone();

    let timing = super::reader::DownloadWait {
        first_interval: Duration::from_millis(5),
        max_interval: Duration::from_millis(10),
        deadline: Duration::from_millis(300),
        tick: Duration::from_secs(5),
    };
    let client = client();
    let started = std::time::Instant::now();
    let err = open_vids(&http!(client, url), &|| false, &timing)
        .err()
        .expect("a start that timed out should be Err");
    match err {
        AppError::GoogleDriveError(detail) => assert!(
            format!("{detail:?}").contains("not done"),
            "the deadline must be reported: {detail:?}"
        ),
        other => panic!("expected the deadline error, got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the call must end at the deadline ({:?})",
        started.elapsed()
    );
    let requests = server.requests();
    assert!(
        !requests.iter().any(|r| r.starts_with("GET ")),
        "the deadline must not lead to the shortcut lookup: {requests:?}"
    );
}

/// **The shortcut lookup after a refused start is bounded too** (PR#3189 review P2): the first
/// attempt, the lookup and the retry share one budget. The lookup's answer stalls for 3 s; the
/// cancellation must end the call long before that.
#[test]
fn vids_download_cancels_a_stalled_shortcut_lookup() {
    use std::time::Duration;

    let cancel = CancelOnEvent::default();
    let server = StallingServer::start(cancel.clone(), |request| {
        if request.starts_with("POST /files/VID/download?mimeType=") {
            StallingAnswer::Now(
                403,
                r#"{"error":{"code":403,"errors":[{"reason":"fileNotDownloadable"}]}}"#,
            )
        } else if request.starts_with("GET /files/VID?fields=")
            && request.contains("shortcutDetails")
        {
            StallingAnswer::StalledBody(r#"{"id":"VID","name":"video"}"#)
        } else {
            StallingAnswer::Now(404, "{}")
        }
    });
    let url = server.url.clone();

    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, url), &cancelled, &quick_wait(60_000))
        .err()
        .expect("a cancelled lookup should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < Duration::from_secs(2),
        "the cancellation must not wait for the stalled lookup ({:?})",
        cancel.elapsed()
    );
}

/// A server that accepts one connection and never answers; `received` fires when a request arrives.
/// The receiver gets `true` once the client closes that connection, `false` if it is still open
/// after 5 s.
fn silent_server(received: CancelOnEvent) -> (String, std::sync::mpsc::Receiver<bool>) {
    use std::io::Read;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local listener");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut buf = [0u8; 1024];
        let closed = loop {
            match stream.read(&mut buf) {
                Ok(0) => break true,
                Ok(_) => received.fire(),
                Err(e) => {
                    break !matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    );
                }
            }
        };
        let _ = tx.send(closed);
    });
    (base, rx)
}

/// **A `downloadUri` whose response headers never come does not hold the call, and its
/// connection is closed when the wait gives up** (PR#3189 review P2). Leaving the request
/// running would pile up a thread and a connection with every cancelled copy.
#[test]
fn vids_download_cancels_a_download_uri_that_never_answers() {
    use std::time::Duration;

    let cancel = CancelOnEvent::default();
    let (silent_base, closed) = silent_server(cancel.clone());
    let silent = format!("{silent_base}/dl/VID");

    let mut server = Server::new();
    let url = server.url();
    let _start = gd_download_start(
        &mut server,
        "VID",
        &format!(
            r#"{{"name":"operations/OP1","done":true,"response":{{"downloadUri":"{silent}"}}}}"#
        ),
    );

    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, url), &cancelled, &quick_wait(60_000))
        .err()
        .expect("a cancelled wait for the headers should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < Duration::from_secs(2),
        "the cancellation must not wait for the silent downloadUri ({:?})",
        cancel.elapsed()
    );
    assert_eq!(
        closed.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        Ok(true),
        "the abandoned downloadUri request must close its connection"
    );
}

/// **An operation request given up on closes its connection** (PR#3189 review P2): the start
/// goes to a server that never answers, and after the cancellation the request must be dropped,
/// not left on its thread.
#[test]
fn vids_download_drops_an_abandoned_operation_request() {
    let cancel = CancelOnEvent::default();
    let (silent_base, closed) = silent_server(cancel.clone());
    let cancelled = || cancel.is_due();
    let client = client();
    let err = open_vids(&http!(client, silent_base), &cancelled, &quick_wait(60_000))
        .err()
        .expect("a cancelled start should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert_eq!(
        closed.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        Ok(true),
        "the abandoned operation request must close its connection"
    );
}

/// **The first token of a Vids download is taken within the budget too** (PR#3189 review P2):
/// a refresh due right at the start must not hold a cancelled copy, and no request is sent
/// once the wait has stopped. The token source blocks for 3 s here.
#[test]
fn vids_download_bounds_the_first_token_too() {
    use std::time::Duration;

    let mut server = Server::new();
    let url = server.url();
    let start = server
        .mock("POST", Matcher::Regex(r"^/files/".to_string()))
        .expect(0)
        .create();

    let cancel = CancelOnEvent::default();
    let reached = cancel.clone();
    let slow_token: crate::infrastructure::rest_cloud_filesystem::FreshToken =
        std::sync::Arc::new(move || {
            reached.fire();
            std::thread::sleep(Duration::from_secs(3));
            Ok("late".to_string())
        });
    let cancelled = || cancel.is_due();
    let client = client();
    let err = super::reader::open_export_with(
        &http!(client, url),
        Path::new("gdrive://VID"),
        &vids_plan(),
        &super::reader::Waiting {
            cancelled: &cancelled,
            fresh_token: &slow_token,
            timing: &quick_wait(60_000),
            started: std::time::Instant::now(),
        },
    )
    .err()
    .expect("a cancelled wait for the first token should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < Duration::from_secs(2),
        "the cancellation must not wait out the first token ({:?})",
        cancel.elapsed()
    );
    start.assert();
}

/// **A token refresh during the wait is bounded too, and no Drive request follows a stop**
/// (PR#3189 review P2). The first token is handed out at once, so the start is sent; the token
/// for the first poll then blocks for 3 s (a refresh waiting for the shared lock and the token
/// endpoint). The cancellation, due once that second token is requested, must end the call long
/// before that, and the poll it was fetched for must not be sent. (The first token alone is covered
/// by `vids_download_bounds_the_first_token_too`.)
#[test]
fn vids_download_does_not_wait_out_a_token_refresh_after_a_cancellation() {
    use std::time::Duration;

    let mut server = Server::new();
    let url = server.url();
    let start = gd_download_start(
        &mut server,
        "VID",
        r#"{"name":"operations/OP1","done":false}"#,
    );
    let poll = server
        .mock("GET", Matcher::Regex(r"^/operations/".to_string()))
        .expect(0)
        .create();

    let cancel = CancelOnEvent::default();
    let reached = cancel.clone();
    let first = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let slow_token: crate::infrastructure::rest_cloud_filesystem::FreshToken =
        std::sync::Arc::new(move || {
            if !first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                reached.fire();
                std::thread::sleep(Duration::from_secs(3));
            }
            Ok("dummy_token".to_string())
        });
    let cancelled = || cancel.is_due();
    let client = client();
    let err = super::reader::open_export_with(
        &http!(client, url),
        Path::new("gdrive://VID"),
        &vids_plan(),
        &super::reader::Waiting {
            cancelled: &cancelled,
            fresh_token: &slow_token,
            timing: &quick_wait(60_000),
            started: std::time::Instant::now(),
        },
    )
    .err()
    .expect("a cancelled wait for the token should be Err");
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert!(
        cancel.elapsed() < Duration::from_secs(2),
        "the cancellation must not wait out the token refresh ({:?})",
        cancel.elapsed()
    );
    start.assert();
    poll.assert();
}

/// The bearer token goes only to Google's hosts over HTTPS or to the API's own origin (#3079):
/// the `downloadUri` is read from a response body.
#[test]
fn the_download_uri_gets_the_token_only_on_google_hosts() {
    use super::reader::may_carry_token;
    let base = "https://www.googleapis.com/drive/v3";
    assert!(may_carry_token(
        "https://www.googleapis.com/download/drive/v3/x",
        base
    ));
    assert!(may_carry_token(
        "https://doc-0s-1c-docs.googleusercontent.com/x",
        base
    ));
    assert!(!may_carry_token("http://www.googleapis.com/x", base));
    assert!(!may_carry_token(
        "https://googleapis.com.evil.example/x",
        base
    ));
    assert!(!may_carry_token("https://example.com/x", base));
    assert!(may_carry_token(
        "http://127.0.0.1:1234/dl",
        "http://127.0.0.1:1234"
    ));
}
