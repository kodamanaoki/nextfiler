use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    EmptyDirRemoval, FileSystem, FileType, SearchableFileSystem, VecSink, WebOpenableFileSystem,
    WritableFileSystem,
};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use crate::infrastructure::rest_cloud_test_support::{
    self, EndpointFixture, ListPageFixture, PaginationFixture, RestCloudProviderCase,
};
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use provider::{BoxProvider, extract_file_id};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ─── Common helpers ─────────────────────────────────────────────────────────────

/// The HTTP client for provider-level tests.
fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// A macro for assembling, by borrow, the `CloudHttp` for provider-level tests.
/// `token` is a dummy (it needs no `AuthService`, and the mock server does not verify the token).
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

/// For FS-level tests (`resolve_existing` / `resolve_virtual_path` / conflict resolution), creates
/// a [`BoxFileSystem`] with the mock server URL injected.
fn create_test_fs(url: &str) -> BoxFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::Box);
    BoxFileSystem::new(auth_service).with_base_url(url)
}

// ─── Common contract (the same type as Google Drive) ────────────────────────────────────────────

/// The case description for hooking Box into the contract harness of
/// [`rest_cloud_test_support`].
///
/// The normalization of `extract_file_id`, the listing mapping, paging, the id issuance of
/// `create_file` and `copy_one` are the same type as Google Drive, so the verification lives on
/// the harness side, and only Box's URL and JSON spellings are placed here.
fn contract_case() -> RestCloudProviderCase {
    RestCloudProviderCase {
        label: "Box",
        service_type: ServiceType::Box,
        path_scheme: "box://",
        extract_file_id,
        root_id: "0",
        write_parent_id: "0",
        list: ListPageFixture {
            // Pin by the URL even that `created_at` (#1748) and `content_modified_at` (#1847) are
            // requested. `content_modified_at` contains `modified_at` as a substring, so name the
            // longer spelling.
            url_pattern: r"^/folders/0/items\?fields=[^&]*content_modified_at[^&]*created_at",
            // **Put different times in `modified_at` and `content_modified_at`** (#1847).
            // With the same value, even if the reading side kept adopting `modified_at` the values
            // would match and it would be green, and a mix-up of the fields could not be detected
            // (the same hole was stepped into in #1835). The `modified_at` side is "a value the
            // implementation must not read" = a decoy.
            body: r#"{
                "total_count": 2,
                "offset": 0,
                "limit": 1000,
                "entries": [
                    {"type":"folder","id":"11","name":"docs","size":0,"modified_at":"2025-05-06T07:08:09-08:00","content_modified_at":"2024-01-02T03:04:05-08:00"},
                    {"type":"file","id":"22","name":"memo.txt","size":42,"modified_at":"2025-05-06T07:08:09-08:00","content_modified_at":"2024-01-02T03:04:05-08:00","created_at":"2023-11-05T01:02:03-08:00"}
                ]
            }"#,
            // 2024-01-02T03:04:05-08:00 = 2024-01-02T11:04:05Z (the `content_modified_at` side)
            file_modified_epoch: 1_704_193_445,
            // 2023-11-05T01:02:03-08:00 = 2023-11-05T09:02:03Z (a time distinct from the modified
            // time)
            file_created_epoch: 1_699_174_923,
        },
        pagination: PaginationFixture {
            // While total_count exceeds the page count, advance the offset and go fetch.
            page1_pattern: r"^/folders/0/items.*offset=0",
            page1_body: r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
            page2_pattern: r"^/folders/0/items.*offset=1",
            page2_body: r#"{"total_count":2,"offset":1,"limit":1,"entries":[{"type":"file","id":"2","name":"b"}]}"#,
        },
        create_file: EndpointFixture {
            path: "/files/content",
            status: 201,
            body: r#"{"total_count":1,"entries":[{"type":"file","id":"77","name":"a.txt"}]}"#,
        },
        copy_one: EndpointFixture {
            path: "/files/10/copy",
            status: 201,
            body: r#"{"type":"file","id":"100","name":"copy.txt"}"#,
        },
    }
}

#[test]
fn box_satisfies_the_rest_cloud_provider_contract() {
    rest_cloud_test_support::assert_contract::<BoxProvider>(&contract_case());
}

#[tokio::test]
async fn box_satisfies_the_rest_cloud_provider_api_contract() {
    rest_cloud_test_support::assert_api_contract::<BoxProvider>(&contract_case()).await;
}

// ─── Reading (provider level) ─────────────────────────────────────────────────

/// If not all items have been fetched yet, `list_page` returns the next offset as the continuation
/// cursor.
#[tokio::test]
async fn test_list_page_returns_next_offset() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a");
    // Only 1 of 2 items so far, so it returns offset=1 of the next page
    assert_eq!(next, Some("1".to_string()));
}

/// `get_metadata` first looks up `/folders/{id}` (in the case of a folder).
#[tokio::test]
async fn test_get_metadata_folder() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://11"))
        .await
        .expect("get_metadata should succeed for folder");
    assert_eq!(item.name, "docs");
    assert_eq!(item.file_type, FileType::Directory);
}

/// When `/folders/{id}` is 404, it falls back to `/files/{id}` and fetches.
#[tokio::test]
async fn test_get_metadata_file_fallback() {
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

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://22"))
        .await
        .expect("get_metadata should fall back to /files");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
}

/// `open_read` normalizes `box://{id}` to a bare id and downloads `/files/{id}/content`.
///
/// **The success route does not go check the kind** (#1864). `expect(0)` is set on `/web_links/*`
/// to pin zero round trips as a contract — if this is loosened, copy, D&D and hashing of an
/// ordinary file all become one round trip heavier.
#[test]
fn test_open_read_strips_box_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC/content".to_string()))
        .with_status(200)
        .with_body("hello box")
        .create();
    let no_kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/".to_string()))
        .with_status(200)
        .expect(0)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("box://ABC"))
        .expect("open_read should normalize box:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello box");
    m.assert();
    no_kind_probe.assert();
}

/// `open_read` of a `web_link` (a Box bookmark) is `Unsupported` (#1864).
///
/// A bookmark has no body bytes, and `/files/{id}/content` gives a 404. That 404 used to **not
/// surface until the first `read()`**, so `cross_fs_copy_items` finished `open_write` first, left a
/// 0-byte container at the destination, and then showed Box's raw JSON in a modal.
#[test]
fn test_open_read_web_link_is_unsupported() {
    let mut server = Server::new();
    let content = server
        .mock("GET", Matcher::Regex(r"^/files/77/content".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404,"code":"not_found"}"#)
        .create();
    let kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/77".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"nf-bookmark"}"#)
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("box://77"))
        .err()
        .expect("a web_link cannot be read, so it should be an Err");

    assert!(
        matches!(err, AppError::Unsupported),
        "a web_link should fall to Unsupported, but got {err:?}"
    );
    content.assert();
    kind_probe.assert();
}

/// An id that does not exist is **not made `Unsupported`** (#1864).
///
/// The kind check exists to tell apart "an id that exists but is not a file", and if
/// `/web_links/{id}` is also 404 the original error is returned as is. If this were folded, even a
/// vanished item or a broken path would be flatly declared "not supported".
#[test]
fn test_open_read_missing_id_keeps_original_error() {
    let mut server = Server::new();
    let _content = server
        .mock("GET", Matcher::Regex(r"^/files/99/content".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404,"code":"not_found"}"#)
        .create();
    let kind_probe = server
        .mock("GET", Matcher::Regex(r"^/web_links/99".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .open_read(&http!(client, url), Path::new("box://99"))
        .err()
        .expect("an id that does not exist should also be an Err");

    assert!(
        matches!(err, AppError::BoxError(_)),
        "the original error should remain, but got {err:?}"
    );
    kind_probe.assert();
}

/// For a single-segment Box path, completes the **ancestor chain up to the root** from
/// `path_collection` (#1778). One round trip regardless of depth.
#[test]
fn test_resolve_virtual_path_fills_parent_chain() {
    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"11","name":"docs","path_collection":{"entries":[
                {"id":"0","name":"All Files"},{"id":"7","name":"work"}]}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![
                    // The spelling of the root (0) is matched to the app-side `Box`, not Box's
                    // `All Files`.
                    ("0".to_string(), "Box".to_string()),
                    ("7".to_string(), "work".to_string()),
                    ("11".to_string(), "docs".to_string()),
                ]
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
    // Do not look up again once per level — `path_collection` returns all levels in one response.
    m.assert();
}

/// The ancestor chain is filled in for a **file** too (#1778).
///
/// It used to hit `/folders/{id}` hard-coded, so a file got a 404 and was passed through
/// untouched. What the tag attachment key (`box://{id}`) points at is mainly files, so unless that
/// is filled in the "Location" column stayed blank. That it was moved to the `/folders` → 404 →
/// `/files` fallback is confirmed **paired with a mock for folders that returns 404**.
#[test]
fn test_resolve_virtual_path_fills_chain_for_a_file() {
    let mut server = Server::new();
    let folder = server
        .mock("GET", Matcher::Regex(r"^/folders/22".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();
    let file = server
        .mock("GET", Matcher::Regex(r"^/files/22".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"file","id":"22","name":"報告書.docx","path_collection":{"entries":[
                {"id":"0","name":"All Files"},{"id":"7","name":"work"}]}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("22".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![
                    ("0".to_string(), "Box".to_string()),
                    ("7".to_string(), "work".to_string()),
                    ("22".to_string(), "報告書.docx".to_string()),
                ]
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
    folder.assert();
    file.assert();
}

/// For a response in which `path_collection` is not returned, the input is returned **as is**
/// (#1778).
///
/// A partial absolute location becomes a "path that starts midway", and since it is
/// self-consistent the matching on the receiving side (`item_location_of`) cannot notice. If it
/// is not complete, falling back to blank is correct.
#[test]
fn test_resolve_virtual_path_keeps_input_without_path_collection() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(segments, vec![("11".to_string(), String::new())]);
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}

/// **Even if** `path_collection` **exists**, the input is returned as is unless the head is the
/// account root (#1821).
///
/// Box's structural pseudo roots are not only `0` — **the trash is id `1`**, and the name at its
/// head depends on the account's locale (in a measurement `ごみ箱`; for an English account
/// `Trash`). If the existence of `path_collection` is read as "complete up to the root", a
/// location that starts with `ごみ箱\…` becomes a `VirtualPath` as is. Moreover `ごみ箱` is an
/// ordinary name that satisfies `is_plain_child_name`, so neither the downstream checks nor the
/// matching on the receiving side (`item_location_of`, which derives the display from the same
/// material) can notice.
#[test]
fn test_resolve_virtual_path_keeps_input_when_chain_starts_in_the_trash() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/33".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"33","name":"docs","path_collection":{"total_count":1,
                "entries":[{"id":"1","name":"ごみ箱"}]}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("33".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(
                segments,
                vec![("33".to_string(), String::new())],
                "no location is built from a chain that has the trash at its head"
            );
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}

// ─── Writing (provider level) ─────────────────────────────────────────────────

/// `create_dir` creates with `POST /folders` and returns the new actual id.
#[tokio::test]
async fn test_create_dir_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/folders")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"newdir"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_dir(&http!(client, url), Path::new("0"), "newdir")
        .await
        .expect("create_dir should succeed");
    assert_eq!(id, PathBuf::from("99"));
}

/// **The name is sent as is, and rejecting is left to the server** (#1855).
///
/// Box does not allow `/` `\` in an item name, so there is no actual harm like Google Drive's, but
/// with the earlier form that "splits the joined spelling back with `Path::file_name()` /
/// `Path::parent()`", instead of that name being rejected with a 400 it **silently pointed at a
/// different parent (a nonexistent id `0/a`)**. That the name and the parent id are as requested
/// is pinned here.
#[tokio::test]
async fn create_dir_sends_the_name_verbatim_and_keeps_the_parent_id() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/folders")
        .match_body(Matcher::Json(serde_json::json!({
            "name": "a/b",
            "parent": { "id": "PARENT_ID" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"a/b"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_dir(&http!(client, url), Path::new("box://PARENT_ID"), "a/b")
        .await
        .expect("the request should reach the server (the server decides whether to reject)");
    assert_eq!(id, PathBuf::from("99"));
    m.assert_async().await;
}

/// An empty name is rejected without a round trip (a request with nothing to create is not thrown
/// at Box, #1855).
///
/// The FS layer also has a gate (#1871), but **`copy_tree` calls this `create_dir` directly to
/// create a container**, so the gate does not reach there. They guard different windows, so both
/// the guard and the test are needed separately.
#[tokio::test]
async fn create_dir_rejects_an_empty_name_without_a_round_trip() {
    let mut server = Server::new_async().await;
    let never = server
        .mock("POST", "/folders")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .create_dir(&http!(client, url), Path::new("box://PARENT_ID"), "")
        .await
        .expect_err("it should fail without a name");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "should be returned as InvalidPath: {err:?}"
    );
    never.assert_async().await;
}

/// `resolve_existing` (via WritableFileSystem) enumerates the parent folder and returns the actual
/// id of the item whose name matches.
#[test]
fn test_resolve_existing_matches_name() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"other.txt"},
                {"type":"file","id":"2","name":"target.txt"}
            ]}"#,
        )
        .expect_at_least(1)
        .create();

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing(Path::new("0"), "target.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(found, Some(PathBuf::from("2")));

    let missing = fs
        .resolve_existing(Path::new("0"), "nope.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(missing, None);
}

/// `rename` executes `PUT /files/{id}` as a file.
#[tokio::test]
async fn test_rename_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(
            &http!(client, url),
            Path::new("box://55"),
            "renamed.txt",
            None,
        )
        .await
        .expect("rename should succeed for file");
}

/// When it is 404 as a file, it falls back to `PUT /folders/{id}` and renames.
#[tokio::test]
async fn test_rename_folder_fallback() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("PUT", "/files/66")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _folder = server
        .mock("PUT", "/folders/66")
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"66","name":"renamed"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://66"), "renamed", None)
        .await
        .expect("rename should fall back to /folders");
}

/// `delete_one` deletes a file with `DELETE /files/{id}`.
#[tokio::test]
async fn test_delete_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://33"))
        .await
        .expect("delete_one should succeed for file");
}

/// When it is 404 as a file, it does `DELETE /folders/{id}?recursive=true` as a folder.
#[tokio::test]
async fn test_delete_one_folder_recursive() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("DELETE", "/files/44")
        .with_status(404)
        .create_async()
        .await;
    let _folder = server
        .mock(
            "DELETE",
            Matcher::Regex(r"^/folders/44\?recursive=true$".to_string()),
        )
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://44"))
        .await
        .expect("delete_one should fall back to recursive folder delete");
}

/// `remove_empty_dir` (#2029) sends a `DELETE /folders/{id}` without `recursive=true`.
/// It must never send the `?recursive=true` DELETE, which would delete everything under it.
#[tokio::test]
async fn remove_empty_dir_sends_a_non_recursive_folder_delete() {
    let mut server = Server::new_async().await;
    let never_recursive = server
        .mock("DELETE", Matcher::Regex("recursive".to_string()))
        .expect(0)
        .create_async()
        .await;
    let _m = server
        .mock("DELETE", "/folders/55")
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let outcome = provider
        .remove_empty_dir(&http!(client, url), Path::new("box://55"))
        .await
        .expect("an empty folder should be removable");
    assert_eq!(outcome, EmptyDirRemoval::Removed);
    never_recursive.assert_async().await;
}

/// When Box returns a 409 `folder_not_empty`, `Err` (a non-empty folder must not be removable).
#[tokio::test]
async fn remove_empty_dir_fails_when_box_reports_folder_not_empty() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/folders/56")
        .with_status(409)
        .with_body(r#"{"code":"folder_not_empty","message":"Folder not empty"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .remove_empty_dir(&http!(client, url), Path::new("box://56"))
        .await;
    assert!(result.is_err(), "a non-empty folder must not be removable");
}

/// `move_one` swaps the parent id (`parent.id` on `PUT /files/{id}`).
#[tokio::test]
async fn test_move_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/20")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"20","name":"m.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("box://20"),
            Path::new("0"),
            None,
            None,
        )
        .await
        .expect("move_one should succeed");
}

/// `open_write` (simple mode) does `POST /files/{id}/content` of the new version on flush.
///
/// flush runs blockingly with `block_on_async`, so calling it directly on a current-thread runtime
/// would block the driver and deadlock. As in production, run it from `spawn_blocking` (= outside
/// the runtime thread).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_simple_new_version() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files/F2/content")
        // Box requires the `attributes` part for an upload version too. This catches a regression
        // where it goes missing.
        .match_body(Matcher::Regex(r#"name="attributes""#.to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"entries":[{"type":"file","id":"F2","name":"a.txt","size":5}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F2"),
                Some(5),
                None,
                None,
            )
            .expect("open_write should succeed");
        writer.write_all(b"hello").expect("write should succeed");
        writer.flush().expect("flush should upload new version");
    })
    .await
    .expect("blocking upload task should not panic");

    m.assert_async().await;
}

/// `open_write` (chunked mode) sends in the order session start → part PUT → commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_chunked_session_commit() {
    let mut server = Server::new_async().await;
    let base = server.url();
    // Session creation (make part_size small so that the part splitting occurs).
    // The part PUT / commit URLs use the session_endpoints of the response, so return the actual
    // URL of the mock server (it does not depend on building the URL ourselves).
    let _sess = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/F1/upload_sessions$".to_string()),
        )
        .with_status(201)
        .with_body(format!(
            r#"{{"id":"S1","part_size":8,"session_endpoints":{{"upload_part":"{base}/files/upload_sessions/S1","commit":"{base}/files/upload_sessions/S1/commit"}}}}"#
        ))
        .create_async()
        .await;
    // Each part PUT (called multiple times)
    let _part = server
        .mock(
            "PUT",
            Matcher::Regex(r"^/files/upload_sessions/S1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"part":{"part_id":"P","offset":0,"size":8,"sha1":"x"}}"#)
        .expect_at_least(2)
        .create_async()
        .await;
    // commit
    let commit = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/upload_sessions/S1/commit$".to_string()),
        )
        .with_status(201)
        .with_body(r#"{"entries":[{"type":"file","id":"F1","name":"big.bin"}]}"#)
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        // Set size_hint above the threshold to make it choose the chunked route (the actual bytes
        // can be few).
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F1"),
                Some(21 * 1024 * 1024),
                None,
                None,
            )
            .expect("open_write should start a session");
        writer.write_all(&[b'x'; 20]).expect("write should succeed");
        writer.flush().expect("flush should commit the session");
    })
    .await
    .expect("blocking upload task should not panic");

    commit.assert_async().await;
}

/// Box's `DELETE /files|folders/{id}` sends to the trash, so permanent deletion is not declared
/// (#862).
#[test]
fn test_does_not_declare_permanent_delete() {
    assert!(!BoxProvider::create().deletes_permanently());
}

/// Box's `DELETE` sends to the trash, and `POST /{kind}/{id}` restores it with the id unchanged
/// (measurement 2026-10-21), so "sent to the trash restorably" is declared (#2713).
#[test]
fn test_declares_restorable_trash() {
    assert!(BoxProvider::create().trashes_restorably());
}

// ─── Restoring from the trash (#2713) ────────────────────────────────────────────────

/// Calls `untrash_one` on `box://{id}`.
async fn untrash(url: &str, id: &str) -> Result<(), AppError> {
    let client = client();
    let provider = BoxProvider::create();
    let p = PathBuf::from(format!("box://{id}"));
    provider
        .untrash_one(&http!(client, url), &p, &p, None)
        .await
}

#[tokio::test]
async fn untrash_restores_file() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files/9")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"9"}"#)
        .expect(1)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("restore");
    m.assert_async().await;
}

/// Fails when: an implementation that makes it gone immediately on a 404.
#[tokio::test]
async fn untrash_falls_through_to_folder_kind() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("POST", "/files/9")
        .with_status(404)
        .create_async()
        .await;
    let folder = server
        .mock("POST", "/folders/9")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"9"}"#)
        .expect(1)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("restore folder");
    folder.assert_async().await;
}

#[tokio::test]
async fn untrash_all_kinds_404_is_path_not_found() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders", "web_links"] {
        server
            .mock("POST", format!("/{kind}/9").as_str())
            .with_status(404)
            .create_async()
            .await;
    }
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

/// Fails when: an implementation that returns `BoxError` as is, or one that makes it
/// `PathNotFound` (it would be discarded from the Undo record, and an item that could be restored
/// is lost).
#[tokio::test]
async fn untrash_name_in_use_is_already_exists_with_name() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(409)
        .with_body(r#"{"type":"error","status":409,"code":"item_name_in_use","message":"x"}"#)
        .create_async()
        .await;
    let _name = server
        .mock("GET", "/files/9/trash")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","name":"a.txt"}"#)
        .create_async()
        .await;
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(
        matches!(&err, AppError::AlreadyExists(n) if n == "a.txt"),
        "{err:?}"
    );
}

#[tokio::test]
async fn untrash_forbidden_but_active_is_ok() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(403)
        .with_body(r#"{"code":"access_denied_insufficient_permissions"}"#)
        .create_async()
        .await;
    let _get = server
        .mock("GET", "/files/9")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","item_status":"active"}"#)
        .create_async()
        .await;
    untrash(&server.url(), "9").await.expect("already restored");
}

#[tokio::test]
async fn untrash_forbidden_and_not_active_is_error() {
    let mut server = Server::new_async().await;
    let _post = server
        .mock("POST", "/files/9")
        .with_status(403)
        .with_body(r#"{"code":"access_denied_insufficient_permissions"}"#)
        .create_async()
        .await;
    let _get = server
        .mock("GET", "/files/9")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"file","id":"9","item_status":"trashed"}"#)
        .create_async()
        .await;
    let err = untrash(&server.url(), "9").await.unwrap_err();
    assert!(matches!(err, AppError::BoxError(_)), "{err:?}");
}

/// A failure that goes through `check_box_response` carries the shared catalog sentence, and the
/// status and the body stay in the diagnostic token.
/// Fails when: the key is lost (an English sentence comes back) / the status or the body is dropped.
#[tokio::test]
async fn http_failure_is_the_shared_sentence_with_status_and_body() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/boom")
        .with_status(500)
        .with_body("quota-body-marker")
        .create_async()
        .await;
    let client = client();
    let resp = client
        .get(format!("{}/boom", server.url()))
        .send()
        .await
        .unwrap();
    let err = provider::check_box_response(resp, "probe")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::BoxError(_)), "{err:?}");
    let m = err.to_string();
    assert!(
        m.contains(&ErrorDetail::key("error-detail-server-operation-failed").to_string()),
        "{m}"
    );
    assert!(m.contains("500"), "{m}");
    assert!(m.contains("quota-body-marker"), "{m}");
}

/// An ordinary deletion via the FS is a DELETE (sent to the trash), and returns material with
/// `trash == src`.
#[test]
fn delete_items_returns_trash_keys_for_box() {
    let mut server = Server::new();
    let m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let items = fs
        .delete_items(&[PathBuf::from("box://33")], None, None, None, None)
        .expect("delete");
    m.assert();
    assert_eq!(
        items,
        vec![crate::domain::file_system::TrashedItem {
            src: PathBuf::from("box://33"),
            trash: PathBuf::from("box://33"),
        }]
    );
}

/// The one item with a 409 goes into neither `restored` nor `gone` (it stays in the Undo record),
/// and the other item is restored.
#[test]
fn restore_trashed_keeps_name_conflict_out_of_restored_and_gone() {
    let mut server = Server::new();
    let _a = server
        .mock("POST", "/files/1")
        .with_status(409)
        .with_body(r#"{"code":"item_name_in_use"}"#)
        .create();
    let _a_name = server
        .mock("GET", "/files/1/trash")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"name":"a.txt"}"#)
        .create();
    let _b = server
        .mock("POST", "/files/2")
        .with_status(201)
        .with_body(r#"{"id":"2"}"#)
        .create();
    let fs = create_test_fs(&server.url());
    let item = |id: &str| crate::domain::file_system::TrashedItem {
        src: PathBuf::from(format!("box://{id}")),
        trash: PathBuf::from(format!("box://{id}")),
    };
    let (outcome, result) = fs.restore_trashed(&[item("1"), item("2")], None, None, None);
    assert_eq!(outcome.restored, vec![PathBuf::from("box://2")]);
    assert!(outcome.gone.is_empty());
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
}

// ─── Conflict resolution for copy/move within the same account (#1153) ──────────────────────────
//
// `supports_native_transfer()` defaults to `true`, so this route does not go through the common
// layer's `cross_fs_copy_items` (= the place that asks about conflicts). It is a flat-id kind, so a
// same-named item at the destination cannot be looked up with `exists` on a composed path, and is
// detected by enumerating the children (`find_existing`).

/// The listing of the destination folder `0`. `a.txt` is already there with id `9`.
///
/// `hits` is "the number of times this mock responds". **`expect` has no effect unless it is
/// called before `create`** (calling it afterwards does not reach a mock that is already
/// registered), so the count is received as an argument. A test that swaps the response midway
/// uses up this count and hands over to the next mock.
fn dest_listing_with_conflict(server: &mut Server, hits: usize) -> mockito::Mock {
    server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2}
            ]}"#,
        )
        .expect(hits)
        .create()
}

/// Fetching the copy source for the comparison material (#801). Box looks up in the order folder
/// → file.
fn source_metadata_mocks(server: &mut Server) -> (mockito::Mock, mockito::Mock) {
    let folder = server
        .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let file = server
        .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a.txt","size":9}"#)
        .create();
    (folder, file)
}

/// When overwrite is chosen, Box's copy has no replace equivalent, so it copies **after deleting
/// the existing id**.
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    // The temporary name is not yet there for the 1st and 2nd enumerations (conflict detection
    // plus checking whether the temporary name is free).
    // It is looked up twice, for conflict detection plus checking whether the temporary name is
    // free.
    let listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    // The 3rd is after the transfer, so the actual item of the temporary name is there (mockito
    // moves, in creation order, from a mock whose expect has been used up to the next mock).
    let listing_after = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2},
                {"type":"file","id":"100","name":"a.txt.nextfiler-replacing","size":9,
                 "modified_at":"2001-02-03T04:05:06+09:00"}
            ]}"#,
        )
        .expect(1)
        .create();
    // Only a provider whose server side does not keep it puts a date-time on the cleanup rename
    // (#1835 / #1847). For Box `server_side_ops_preserve_modified_time()` is `true` —
    // `content_modified_at` is inherited by a copy and kept by `PUT {name}` too, so there is no
    // reason to put it on again. **The actual item of the temporary name declares a date-time**,
    // so an implementation that restores without looking at the declaration would add one useless
    // `PUT` here (invisible to the user, but the round trips actually increase).
    let restore = server
        .mock("PUT", "/files/100")
        .match_body(Matcher::Regex("content_modified_at".to_string()))
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a.txt.nextfiler-replacing",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt.nextfiler-replacing"}"#)
        .expect(1)
        .create();
    let delete = server
        .mock("DELETE", "/files/9")
        .with_status(204)
        .expect(1)
        .create();
    let rename = server
        .mock("PUT", "/files/100")
        .match_body(Matcher::Json(serde_json::json!({ "name": "a.txt" })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    // It is a flat id, so the actual name is taken from the `names` the caller carries along
    // (#467).
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    copy.assert();
    listing_after.assert();
    delete.assert();
    rename.assert();
    restore.assert();
    assert!(conflict.overwrote());
}

/// A same-named item that differs only in case is also detected as a conflict (review finding
/// P2).
///
/// Box makes names within the same folder unique case-insensitively, so sending `report.txt` for
/// an existing `Report.txt` is an **ordinary conflict**. With an exact-match comparison it would
/// be read as "no conflict" and fail with Box's 409 (`item_name_in_use`) without showing the
/// confirmation.
#[test]
fn copy_items_detects_conflict_ignoring_case() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Report.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // A delegate that chooses Skip. If it was detected as a conflict, not a single request is sent.
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["report.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// A same-named item that differs only in diacritics is also detected as a conflict (#1162).
///
/// Box makes names unique case-insensitively **and in addition accent-insensitively** (as told by
/// Box staff: "File/folder names are case-insensitive ... and accent-insensitive"). Sending
/// `tèst.txt` for an existing `Test.txt` is an ordinary conflict for Box, and a comparison that
/// folds only case read it as "no conflict" and failed with a 409 (`item_name_in_use`) without
/// showing the confirmation.
#[test]
fn copy_items_detects_conflict_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // A delegate that chooses Skip. If it was detected as a conflict, not a single request is sent.
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// The free-name determination of "Keep both" also shares the same equivalence rule (#1162).
///
/// If `tèst.txt` is sent with "Keep both" to a destination that has `Test.txt` and `Test~1.txt`,
/// `tèst~1.txt` is the same name as `Test~1.txt` from Box's point of view and so is not free. If
/// the rule is shared, it advances to `tèst~2.txt`. If only the detection were fixed and the
/// free-name determination left behind, the confirmation would appear but the chosen result would
/// fail with a 409.
#[test]
fn copy_items_keep_both_skips_names_taken_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2},
                {"type":"file","id":"11","name":"Test~1.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "tèst~2.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"tèst~2.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    copy.assert();
}

/// "Keep both" puts the alternate name decided by `resolve_duplicate_name` into the `name` of the
/// copy.
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// **No round trip is paid for a date-time that the server side keeps** (#1835 / #1847).
///
/// For Box `timestamp_change_support()` is `ModifiedOnly`, so a gate that looks only at that
/// declaration would run the round trip. The ground for not running it is the other one,
/// `server_side_ops_preserve_modified_time()` — `content_modified_at` is **inherited
/// automatically** by the copy destination (measurement 2026-08-24: even a different date-time put
/// in the body of `POST /copy` is ignored and the copy source's value wins), so the value to pass
/// is not needed at all.
///
/// **These two declarations are on different axes, and either alone does not decide whether there
/// is a round trip.** This is the only FS-level arm that fails when the latter is dropped (the
/// provider-level contract can only see "do not put it in the body", and lets an implementation
/// that fetches and then discards it slip through).
///
/// What is watched is **not fetching** (`expect(0)`). Watching only "not sending" would let an
/// implementation that fetches and then discards pass green — invisible to the user, but the
/// round trips actually increase by the item count.
#[test]
fn copy_items_spend_no_round_trip_on_a_timestamp_the_server_preserves() {
    let mut server = Server::new();
    // No conflict = the fetch of the comparison material (#801) does not run either, so the only
    // reason to look up the copy source would be the date-time.
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .create();
    let src_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
        .expect(0)
        .create();
    let src_file = server
        .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    src_folder.assert();
    src_file.assert();
    copy.assert();
}

/// **No round trip for a rename is paid for a date-time that the server side keeps** (#1845 /
/// #1847).
///
/// The common layer fetches the current modified time before a rename, but only when the date-time
/// needs to be put on again. Box's `PUT {name}` keeps the `content_modified_at` that the reading
/// side adopts (only the unread `modified_at` advances; measurement 2026-08-24), so an F2 rename
/// must remain a single `PUT`.
///
/// Google Drive is the opposite here: a PATCH carrying `name` advances `modifiedTime` to the
/// current time, so it fetches and puts it on again (#1845). **Even among those that "keep the
/// date-time", there is a side that needs a round trip and a side that does not.**
///
/// What is watched is **not fetching** (`expect(0)`). Watching only what is sent would let an
/// implementation that fetches and then discards pass green — invisible to the user, but the round
/// trips actually increase on every rename.
#[test]
fn rename_spends_no_round_trip_on_a_timestamp_the_server_preserves() {
    let mut server = Server::new();
    let src_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/55".to_string()))
        .expect(0)
        .create();
    let src_file = server
        .mock("GET", Matcher::Regex(r"^/files/55\?".to_string()))
        .expect(0)
        .create();
    let put = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed.txt" })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(Path::new("box://55"), "renamed.txt", None)
        .expect("rename should succeed");

    src_folder.assert();
    src_file.assert();
    put.assert();
}

// ─── Modified time (#1847) ───────────────────────────────────────────────────────

/// The modified time in a listing is taken from `content_modified_at` (#1847).
///
/// **A difference appears only with a response that returns a time different from `modified_at`.**
/// Even on a real account these two are normally the same value, and they diverge only for an item
/// whose content was touched after upload (measurement 2026-08-24: a 2-week difference on
/// `Book.xlsx`). If it is pinned with a fixture of the same value, it is green whichever one the
/// reading side looks at.
#[tokio::test]
async fn the_modified_time_comes_from_content_modified_at() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"a.txt",
                 "modified_at":"2026-08-08T16:11:41-07:00",
                 "content_modified_at":"2026-07-25T17:43:29-07:00"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    // 2026-07-25T17:43:29-07:00 = 2026-07-26T00:43:29Z
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_785_026_609)),
        "content_modified_at should be adopted (modified_at is not read)"
    );
}

/// A `web_link` does not have `content_modified_at`, so it falls to `modified_at` (#1847).
///
/// **This is not a defensive arm but an arm that is reached.** Measurement 2026-08-24: this field
/// appears neither in the response of `POST /web_links` nor in a listing row of
/// `/folders/{id}/items`. `to_file_item` passes everything but a folder as a `File`, so dropping
/// the fallback leaves the modified time blank only for Box bookmarks — a regression in which a
/// value that is shown now disappears, and this single test is the only one that catches it.
#[tokio::test]
async fn a_web_link_falls_back_to_modified_at() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"web_link","id":"7","name":"probe-link",
                 "modified_at":"2026-08-24T02:30:01-07:00"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    // 2026-08-24T02:30:01-07:00 = 2026-08-24T09:30:01Z
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_787_563_801)),
        "content_modified_at is absent, so it should fall to modified_at"
    );
}

/// The listing returns a `web_link` carrying the subkind ([`ItemSubkind::Bookmark`]) (#1873).
///
/// **`file_type` stays as before for all 3 kinds** (everything but a folder is a `File`), and only
/// the added axis is new. If this value does not reach the presentation layer, path copy emits
/// `/file/{id of the web_link}` (a 404 inside Box) — this is why #1859 could fix only the
/// execution route.
#[tokio::test]
async fn list_page_carries_the_web_link_subkind() {
    use crate::domain::file_system::{FileType, ItemSubkind};

    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":3,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"123","name":"memo.txt"},
                {"type":"folder","id":"456","name":"Docs"},
                {"type":"web_link","id":"48284096920","name":"Folder1 へのリンク"}
            ]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, _next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    let seen: Vec<_> = items
        .iter()
        .map(|i| (i.file_type, i.subkind))
        .collect::<Vec<_>>();
    assert_eq!(
        seen,
        vec![
            (FileType::File, None),
            (FileType::Directory, None),
            (FileType::File, Some(ItemSubkind::Bookmark)),
        ],
        "only a web_link should have a subkind, and file_type should be as before"
    );
}

/// `update_modified_time` `PUT`s `content_modified_at` and normalizes `box://` to a bare id.
#[tokio::test]
async fn update_modified_time_puts_content_modified_at() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should succeed");

    m.assert_async().await;
}

/// **Sub-seconds are dropped when sending** (#1847).
///
/// Box does not accept a spelling that includes sub-seconds as RFC 3339, and returns a 400 `not a
/// valid rfc 3339 formatted date` (measurement 2026-08-24). The values received by the reading
/// side are always second-precision, so there is no difference on a route that reads and writes
/// back — what matters is when a value the user specified or a date-time carried from local
/// (#1827) had sub-seconds, and only that gives a 400 in-app.
///
/// Google Drive is the opposite here: the contract breaks unless even the sub-seconds are passed
/// (#1845). **For the same single `SystemTime`, there is a provider that rounds and a provider
/// that does not.**
#[tokio::test]
async fn update_modified_time_drops_the_sub_second_part() {
    let mut server = Server::new_async().await;
    // If a fractional part appears, the exact match is missed, mockito returns 501 and the test
    // fails.
    let m = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::new(981_173_106, 123_456_789),
        )
        .await
        .expect("update_modified_time should succeed");

    m.assert_async().await;
}

/// A date before 1970 is sent as that date, not as 1970-01-01 (#3457). The sub-second part is
/// dropped toward the past, as for a date after 1970.
#[tokio::test]
async fn update_modified_time_sends_a_date_before_1970() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("PUT", "/files/55")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "1960-01-01T12:00:00Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    // 1960-01-01T12:00:00.250Z.
    let mtime = SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(315_576_000)
        + std::time::Duration::from_millis(250);
    provider
        .update_modified_time(&http!(client, url), Path::new("box://55"), mtime)
        .await
        .expect("a date before 1970 is sent as is");

    m.assert_async().await;
}

/// The modified time of a folder can also be changed. The kind cannot be told from the id alone,
/// so after seeing the 404 of `PUT /files/{id}` it falls to `PUT /folders/{id}` (via the same
/// `update_item` as rename / move).
///
/// A selection for a bulk timestamp change can include folders, so if this fails the declaration
/// of `ModifiedOnly` becomes a lie for folders only.
#[tokio::test]
async fn update_modified_time_falls_back_to_the_folder_endpoint() {
    let mut server = Server::new_async().await;
    let file = server
        .mock("PUT", "/files/11")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("PUT", "/folders/11")
        .match_body(Matcher::Json(serde_json::json!({
            "content_modified_at": "2001-02-03T04:05:06Z"
        })))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://11"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should fall back to the folder endpoint");

    file.assert_async().await;
    folder.assert_async().await;
}

/// A timestamp change of a `web_link` (a Box bookmark) is `Unsupported` (#1847 review P2).
///
/// `timestamp_change_support()` can be declared only per FS, so even when a web_link mixed into a
/// listing is selected, the dialog enables the modified time. Measurement 2026-08-24:
/// `PUT /files|folders/{id}` is **404 for both** (`f_{id}` / `d_{id}` not found), so as it is, the
/// actual item exists but a false error saying "not found" results.
///
/// **Routing to `/web_links/{id}` is wrong** — even with `content_modified_at` it returns 200 and
/// is silently ignored, and `modified_at` advances to "now" with that PUT (the version of "it says
/// success but nothing changes" that #1828 discarded, advancing in the direction opposite to what
/// was specified).
#[tokio::test]
async fn update_modified_time_reports_unsupported_for_a_web_link() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders"] {
        server
            .mock("PUT", format!("/{kind}/77").as_str())
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create_async()
            .await;
    }
    // The kind check. It is **looked up only after `update_item` is exhausted**, so this being
    // exactly once is itself the flip side of "no round trip was added to the success route".
    let probe = server
        .mock("GET", "/web_links/77")
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"wl"}"#)
        .expect(1)
        .create_async()
        .await;
    // It must not be used as a routing destination. If it is hit, a "silently ignored PUT" is
    // being sent. **In #1858 rename, move, delete and copy added `web_links` as a third family, so
    // this expect(0) is the only check that pins "only the modified time stays at 2 families"
    // (`KINDS_TIMESTAMP`)**. If it is removed, the timestamp change stays green even if it
    // regresses to "it says success but nothing changes".
    let wrong = server
        .mock("PUT", "/web_links/77")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://77"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(crate::domain::error::AppError::Unsupported)),
        "Unsupported should be returned for a web_link: {result:?}"
    );
    probe.assert_async().await;
    wrong.assert_async().await;
}

/// **An id that truly does not exist keeps the original error** (#1847 review P2).
///
/// If "neither a file nor a folder" were uniformly folded into `Unsupported`, a vanished item or a
/// mistyped id would be reported as "this operation is not supported". `Unsupported` can be stated
/// flatly only when it was **confirmed** to be a web_link, so if the kind check gives 404 the
/// original error is kept.
///
/// The type of the original error is not asserted — a 404 up to the last family gives
/// `PathNotFound`, but that is decided by the order of the families (`try_item_kinds` of #1858)
/// and is not something this contract may rely on. The contract wanted here is "**do not flatly
/// state it is unsupported**", so only that is looked at.
#[tokio::test]
async fn update_modified_time_keeps_the_original_error_for_a_missing_id() {
    let mut server = Server::new_async().await;
    for kind in ["files", "folders"] {
        server
            .mock("PUT", format!("/{kind}/404404").as_str())
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create_async()
            .await;
    }
    let probe = server
        .mock("GET", "/web_links/404404")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://404404"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(ref e) if !matches!(e, crate::domain::error::AppError::Unsupported)),
        "an id that does not exist must not be folded into Unsupported: {result:?}"
    );
    probe.assert_async().await;
}

/// **When the kind cannot be confirmed, do not flatly state it is unsupported** (#1847 review P2).
///
/// `is_web_link` returns `false` when the communication itself fails. If that were `true`, a
/// **transient failure such as being out of range, an expired token or a Box outage would be
/// reported as "this item is not supported"** — the user would take something that a retry fixes
/// as unsupported.
///
/// This arm cannot be stepped on with a mock server (as long as a response comes back it always
/// has a status), so the connection itself is made to fail by pointing at a **port nobody is
/// listening on**.
#[tokio::test]
async fn update_modified_time_keeps_the_original_error_when_the_probe_cannot_connect() {
    // Nothing listens on 127.0.0.1:1, and it is loopback, so the connection is refused
    // immediately.
    let url = "http://127.0.0.1:1".to_string();
    let client = client();
    let provider = BoxProvider::create();
    let result = provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://77"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await;

    assert!(
        matches!(result, Err(ref e) if !matches!(e, crate::domain::error::AppError::Unsupported)),
        "if the kind cannot be confirmed it must not be folded into Unsupported: {result:?}"
    );
}

/// **No kind check is added to the success route** (#1847 review P2).
///
/// The determination runs only **after** `update_item` ended in `PathNotFound`. An ordinary
/// timestamp change on a file must remain a single `PUT /files/{id}`.
#[tokio::test]
async fn update_modified_time_spends_no_probe_on_the_success_path() {
    let mut server = Server::new_async().await;
    let put = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;
    let probe = server
        .mock("GET", "/web_links/55")
        .expect(0)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .update_modified_time(
            &http!(client, url),
            Path::new("box://55"),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(981_173_106),
        )
        .await
        .expect("update_modified_time should succeed");

    put.assert_async().await;
    probe.assert_async().await;
}

/// "Keep both" for a move puts `name` on the same `PUT /files/{id}` as the parent swap and
/// finishes in one round trip.
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let mv = server
        .mock("PUT", "/files/10")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
            "name": "a~1.txt",
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    mv.assert();
}

/// **A transfer to the same folder does not delete the copy source** (#1153).
///
/// A flat-id kind cannot derive `src.parent()`, so the UI-side no-op guard
/// (`domain::drop_target::is_redundant_transfer`) is slipped through. The same-named item found at
/// the destination is the copy source itself, so even if overwrite is chosen it must not proceed to
/// deleting the existing item (if it did, the copy source would vanish and the following copy
/// would also fail against the vanished id).
#[test]
fn copy_items_into_same_folder_never_deletes_the_source() {
    let mut server = Server::new();
    // The copy source itself (id 10) is in the listing of the destination folder `0` = a transfer
    // to the same folder.
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"10","name":"a.txt","size":9}
            ]}"#,
        )
        .create();
    let delete = server.mock("DELETE", "/files/10").expect(0).create();
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // It must not delete even with a delegate that chooses "Overwrite".
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("same-folder copy should be a silent no-op");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// With no conflict it is a single request as before, with neither a deletion nor an alternate
/// name in between.
#[test]
fn copy_items_without_conflict_sends_plain_copy() {
    let mut server = Server::new();
    let listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// **Folders are also thrown at the server-side copy** (#1844).
///
/// The default of `copies_folders()` is `true`, and Box does not override it — because
/// `/folders/{id}/copy` accepts folders. Only Google Drive has the common layer reproduce the
/// hierarchy (`files.copy` rejects with 403 `cannotCopyFile`), and this watches, as a pair, that
/// **that replacement has not extended this far**.
///
/// It also checks **that the source's metadata is not fetched** (`expect(0)`). For Box
/// `timestamp_change_support()` is `None`, so there is no date-time to put on and no need to tell
/// whether it is a folder — if both declarations are at their defaults the round trips should stay
/// at one, and an implementation that fetches and then discards would pass green if only what is
/// sent were looked at.
///
/// The `POST /files/{id}/copy` returning 404 is the file/folder discrimination fallback
/// (`copy_one` tries files → folders in that order), and this is Box-specific spelling.
#[test]
fn copy_items_sends_a_folder_to_the_server_side_copy() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .create();
    let metadata = server
        .mock(
            "GET",
            Matcher::Regex(r"^/(files|folders)/11(\?|$)".to_string()),
        )
        .expect(0)
        .create();
    let as_file = server
        .mock("POST", "/files/11/copy")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .expect(1)
        .create();
    let as_folder = server
        .mock("POST", "/folders/11/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"110","name":"docs"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["docs".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://11")],
        Some(&names),
        None,
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("folder copy should succeed");

    metadata.assert();
    as_file.assert();
    as_folder.assert();
}

// ─── External open (#858) ─────────────────────────────────────────────────────

/// An ordinary file becomes `/file/{id}` in **one round trip** (#1859).
///
/// That the order of the families is files first is pinned with `expect(0)` on `/folders/*` and
/// `/web_links/*`. If this is loosened, every execution would first fire 1 to 2 round trips at
/// families that do not hit.
#[test]
fn browser_url_resolves_a_file_in_one_round_trip() {
    let mut server = Server::new();
    let as_file = server
        .mock("GET", Matcher::Regex(r"^/files/123456".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"123456"}"#)
        .expect(1)
        .create();
    let as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/".to_string()))
        .with_status(200)
        .expect(0)
        .create();
    let as_web_link = server
        .mock("GET", Matcher::Regex(r"^/web_links/".to_string()))
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://123456")).unwrap(),
        "https://app.box.com/file/123456"
    );
    as_file.assert();
    as_folder.assert();
    as_web_link.assert();
}

/// **A bookmark is `/web_link/{id}`** (#1859).
///
/// Measurement 2026-08-26: Box redirected `app.box.com/web_link/48284096920` to the referenced
/// target, and it landed on `app.box.com/folder/394572347602`. Left as `/file/{id}`, it gives a 404
/// page inside Box (`お探しのページが見つかりません。` ("The page you are looking for cannot be
/// found.")).
#[test]
fn browser_url_uses_the_web_link_route_for_a_bookmark() {
    let mut server = Server::new();
    let _as_file = server
        .mock("GET", Matcher::Regex(r"^/files/77".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let _as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/77".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let as_web_link = server
        .mock("GET", Matcher::Regex(r"^/web_links/77".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"nf-bookmark"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://77")).unwrap(),
        "https://app.box.com/web_link/77"
    );
    as_web_link.assert();
}

/// Even when a folder is passed, it becomes `/folder/{id}` (#1859).
///
/// Today's call site (`open_directly`) rejects directories, so it is not reached, but **that
/// property belongs to the caller**, and it would be reached once another route such as `.url`
/// resolution (#1063) starts handling Box. The earlier hard-coded `is_dir: false` silently made
/// `/file/{id}` there.
#[test]
fn browser_url_maps_a_folder_to_the_folder_route() {
    let mut server = Server::new();
    let _as_file = server
        .mock("GET", Matcher::Regex(r"^/files/900".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let as_folder = server
        .mock("GET", Matcher::Regex(r"^/folders/900".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"900"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://900")).unwrap(),
        "https://app.box.com/folder/900"
    );
    as_folder.assert();
}

/// An id that is in no family produces no URL and gives `PathNotFound` (#1859).
///
/// It used to compose without asking the kind, so **it returned a URL even for a vanished item**,
/// and this was not known until the browser showed Box's 404. `web_open_uri` normalizes this Err
/// into `ExternalOpenUnavailable`, so it reaches the user as a toast.
#[test]
fn browser_url_reports_not_found_for_an_unknown_id() {
    let mut server = Server::new();
    for kind in ["files", "folders", "web_links"] {
        server
            .mock("GET", Matcher::Regex(format!(r"^/{kind}/404404")))
            .with_status(404)
            .with_body(r#"{"type":"error","status":404}"#)
            .create();
    }

    let fs = create_test_fs(&server.url());
    let err = fs
        .browser_url(&PathBuf::from("box://404404"))
        .expect_err("it should be an Err when every family is 404");
    assert!(
        matches!(err, AppError::PathNotFound(ref p) if p == "box://404404"),
        "should be PathNotFound(box://404404), but got {err:?}"
    );
}

/// Box has no direct Office link, so execution always falls to the browser route (#858).
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.box.com/2.0");
    assert!(fs.document_url(&PathBuf::from("box://123456")).is_err());
}

// ─── Server-side search (#1301) ──────────────────────────────────────────

/// A name search puts **the id of the base** in `ancestor_folder_ids` and only `name` in
/// `content_types`.
///
/// If `ancestor_folder_ids` is missing, the whole account becomes the target, and files from
/// unrelated places line up even though the search was meant to be narrowed to a folder as the
/// origin. Looking at the results alone, this cannot be told apart from "there happened to be
/// none", so it is pinned on the request URL side.
#[test]
fn search_scopes_to_the_base_folder_by_name_only() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(
                // Pin even that `content_modified_at` (#1847) and `created_at` (#1748) are
                // requested. mockito does not interpret `fields=` and returns the body as is, so
                // unless it is checked on the URL side it stays green even if the request is
                // dropped. It is **a constant separate from the listing's (`ITEM_FIELDS`)**, so
                // unless it is pinned here, fields could go missing from the search side alone
                // without being noticed.
                r"^/search\?query=report&ancestor_folder_ids=99&content_types=name&fields=[^&]*content_modified_at[^&]*created_at"
                    .to_string(),
            ),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "22", "name": "report.txt", "size": 42,
                  "modified_at": "2026-03-04T05:06:07+00:00",
                  "content_modified_at": "2026-01-02T03:04:05+00:00",
                  "created_at": "2025-11-05T09:02:03+00:00"}
               ], "total_count": 1, "offset": 0}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("report"),
        &mut sink,
        None,
    )
    .expect("search should succeed");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // The path of the result is `box://{id}`. With a bare id, recursive enumeration and external
    // open would not connect.
    assert_eq!(sink.items[0].path, PathBuf::from("box://22"));
    // The creation time is also carried in search results (#1748). Like the "Location" column, it
    // is visible through `search://`.
    assert_eq!(
        sink.items[0].created,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_333_323))
    );
    assert_ne!(
        sink.items[0].created, sink.items[0].last_modified,
        "the creation time and the modified time should be resolved separately"
    );
    // The modified time of a search result is also taken from `content_modified_at` (#1847). The
    // response has a different time in `modified_at`, so a mix-up on the reading side fails here.
    assert_eq!(
        sink.items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_323_045)),
        "content_modified_at should be adopted (modified_at is not read)"
    );
}

/// `file_content` is added to the targets only when `content:` is specified.
#[test]
fn search_adds_file_content_for_content_queries() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"content_types=name%2Cfile_content".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"entries": [], "total_count": 0, "offset": 0}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("0"),
        &SearchQuery::parse_omnibar_text("content:needle"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
}

/// The offset is advanced until `total_count` is reached. If cut off at page 1, it is misread as
/// "not found".
#[test]
fn search_advances_the_offset_until_total_count() {
    let mut server = Server::new();
    let _p1 = server
        .mock("GET", Matcher::Regex(r"^/search\?.*offset=0$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "1", "name": "a.txt"}],
                "total_count": 2, "offset": 0}"#,
        )
        .create();
    let _p2 = server
        .mock("GET", Matcher::Regex(r"^/search\?.*offset=1$".to_string()))
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "2", "name": "b.txt"}],
                "total_count": 2, "offset": 1}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new("0"), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
}

/// Box rejects a request whose offset exceeds 10000 with a 400, so the continuation cursor is
/// stopped there. If it were not stopped, a search with many hits would always end in an error at
/// the end.
///
/// This is checked with a **response that declares `total_count` still has items remaining**. With
/// a response that has no remaining items, it cannot be told apart from the ordinary cut-off
/// (`fetched >= total_count`), and it would be green even if the limit determination were slipped
/// through.
#[tokio::test]
async fn search_stops_the_cursor_before_the_offset_limit() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/search\?.*offset=10000$".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [{"type": "file", "id": "1", "name": "a.txt"}],
                "total_count": 50000, "offset": 10000}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let (items, next) = BoxProvider
        .search_page(
            &http!(client, url),
            Path::new("0"),
            &SearchQuery::new("a"),
            Some("10000".to_string()),
        )
        .await
        .expect("search_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(
        next, None,
        "the continuation cursor should not be returned once the offset limit is reached (even if items remain)"
    );
}

/// **The "Location" column also appears for server-side search results** (#1301 × #1303).
///
/// Box's search results return only an id, so `fields=path_collection` is requested and **only the
/// names after the origin id** are joined. Including the origin itself and what is above it would
/// make the column show levels above the place the user is looking at. Three cases are lined up:
/// directly under the origin (`None`), one level below, and when the origin is not found.
///
/// The third is an **absolute location** (#1819). The spelling of the root is matched to the
/// app-side `Box` rather than the locale-dependent name Box returns (`すべてのファイル` /
/// `All Files`), and the head is placed outside the segments as [`RelativeLocation::root`]. That
/// it is not only a matter of display is pinned by
/// [`fallback_location_is_absolute_so_keepdir_transfer_does_not_reproduce_it`].
#[test]
fn search_results_carry_their_location_relative_to_the_base() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}},
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 3, "offset": 0}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
    let rows: Vec<(String, Option<String>)> = sink
        .items
        .iter()
        .map(|i| {
            (
                i.name.clone(),
                i.relative_dir.as_ref().map(|r| r.display().to_string()),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            // The origin itself is last = directly under the origin. If the origin were included,
            // "Work" would appear.
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // The origin id is not in the chain. It cannot be made relative, so it becomes an
            // absolute location, and the spelling of the root is matched to the app-side `Box`
            // rather than the `すべてのファイル` that Box returns (#1819).
            ("elsewhere.txt".to_string(), Some("Box/Other".to_string())),
        ]
    );

    // Look even at the distinction between relative and absolute. If `root` stays `None` even
    // when the display is right, hierarchy-reproducing copy would create `Box\Other\` at the
    // destination (#1645 / #1772).
    let by_name = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the results"))
    };
    let relative = by_name("nested.txt")
        .relative_dir
        .as_ref()
        .expect("location");
    assert_eq!(
        relative.root(),
        None,
        "the side where the origin was found stays relative"
    );
    let absolute = by_name("elsewhere.txt")
        .relative_dir
        .as_ref()
        .expect("location");
    assert_eq!(
        absolute.root(),
        Some("Box"),
        "the head that cannot be split back is outside the segments"
    );
    let segments: Vec<&str> = absolute.segments().iter().map(|s| s.as_ref()).collect();
    assert_eq!(
        segments,
        vec!["Other"],
        "the root is not left in the segments (if left, it would be created at the destination)"
    );
}

/// **Server-side search results carry the canonical location of the location folder** (#1947).
///
/// Box is a flat id, so the ancestors cannot be traced from a row (`box://{id}`). The limiting by
/// location of auto-attach rules (#1455) is determined by this value, so an `id:name` pair needs
/// to be carried separately from the list of names. `path_collection` runs from the root to the
/// direct parent, so the chain points as is at the location folder.
///
/// **The spelling of the head is matched to `Box`.** It is matched by prefix against the limiting
/// by location, so a mix of the locale-dependent `すべてのファイル` would match not a single item.
/// Even on the side where the origin is not in the chain (#1819), the location can be built — an
/// axis separate from whether the "Location" column is relative or absolute.
#[test]
fn search_results_carry_the_canonical_location_of_their_folder() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}},
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 3, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let location_of = |name: &str| -> Option<String> {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the results"))
            .relative_dir
            .as_ref()
            .and_then(|r| r.location())
            .map(|l| l.to_canonical_url())
    };
    let expected = |segments: &[(&str, &str)]| -> Option<String> {
        Some(
            VirtualPath::Box {
                segments: segments
                    .iter()
                    .map(|(id, name)| (id.to_string(), name.to_string()))
                    .collect(),
            }
            .to_canonical_url(),
        )
    };

    assert_eq!(
        location_of("nested.txt"),
        expected(&[("0", "Box"), ("99", "Work"), ("100", "2024"), ("101", "Q1")]),
        "points at the location folder itself (the id of the item itself is not included)"
    );
    assert_eq!(
        location_of("elsewhere.txt"),
        expected(&[("0", "Box"), ("500", "Other")]),
        "the location can be built even when the origin is not in the chain"
    );
    assert_eq!(
        location_of("direct.txt"),
        None,
        "directly under the origin the location itself is `None` (the witness is built from the base)"
    );
}

/// **Server-side search also honors a limiting by "location" deeper than the base** (#1947).
///
/// The scan (`SearchFileSystem::walk`) side is pinned to the same thing by
/// `a_location_scoped_rule_matches_below_a_shallower_search_base` in `search_filesystem.rs`, but
/// **the entry that carries the location is different** — that one is
/// `RelativeLocation::child`, and this one is the `with_location` of [`search_relative_dir`]. If
/// only the value were asserted, a change that breaks only one of the entries (for example the
/// consumer coming to trust only what derives from `child`) would slip through. That is why it is
/// passed from the producer (Box's search response) all the way to `TagCondition` (the `tag:`
/// filter).
///
/// The base is `Work` and the limiting is `2024`, one level below it. `nested.txt` is in
/// `2024/Q1` and so matches, and `direct.txt` directly under the base is outside the limiting and
/// drops — when it was represented by the base, the former dropped as well.
#[test]
fn a_location_scoped_rule_matches_below_a_shallower_server_search_base() {
    use crate::application::tag_manager::TagManager;
    use crate::application::tag_rule::TagRule;
    use crate::domain::file_system::collect_directory;
    use crate::domain::tag::{TagColor, TagStore};
    use crate::infrastructure::search_filesystem::SearchFileSystem;
    use std::sync::Arc;

    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "1", "name": "direct.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"}]}},
                 {"type": "file", "id": "2", "name": "nested.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "99", "name": "Work"},
                    {"id": "100", "name": "2024"}, {"id": "101", "name": "Q1"}]}}
               ], "total_count": 2, "offset": 0}"#,
        )
        .create();

    let segments = |pairs: &[(&str, &str)]| VirtualPath::Box {
        segments: pairs
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect(),
    };
    // The base of the search. `to_fs_path()` becomes a bare id (`99`).
    let base = segments(&[("0", "Box"), ("99", "Work")]);
    // The limiting is one level deeper than the base. The canonical URL form, the same as what the
    // user pastes into the "Location" field.
    let under = segments(&[("0", "Box"), ("99", "Work"), ("100", "2024")]).to_canonical_url();

    let store = TagManager::new();
    let id = store.create("重要", TagColor::Red).id;
    store.set_rules(vec![TagRule::new(id, "", &under, true)]);

    let search_fs = SearchFileSystem::with_server_search(
        Arc::new(create_test_fs(&server.url())),
        base,
        SearchQuery::parse_omnibar_text("tag:重要"),
    )
    .with_tag_store(Some(Arc::new(store) as Arc<dyn TagStore>));

    let names: Vec<String> =
        collect_directory(&search_fs, Path::new("search://box%3A%2F%2F99?q=x"))
            .expect("the search should succeed")
            .iter()
            .map(|i| i.name.clone())
            .collect();
    assert_eq!(
        names,
        vec!["nested.txt"],
        "represented by the base it gives 0 items (the base `Work` is not under the limiting `2024`)"
    );
}

/// **No location is built** from a chain that is not complete up to the account root
/// (#1947 × #1821).
///
/// Building `box://0:Box/…` from a chain with the trash (id `1`) at its head would give a value
/// that **points at a nonexistent place although it is self-consistent**, and the matching on the
/// receiving side cannot notice (#1778). The limiting by location then falls to the side that
/// represents it by the base — the usual way of falling: exclude what cannot be confirmed.
#[test]
fn search_location_is_not_built_from_a_chain_that_misses_the_account_root() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "trashed.txt",
                  "path_collection": {"total_count": 1, "entries": [
                    {"id": "1", "name": "ごみ箱"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let rel = sink
        .items
        .first()
        .expect("one item returned")
        .relative_dir
        .as_ref()
        .expect("the location is carried (#1819)");
    assert!(
        rel.location().is_none(),
        "no location may be built from a chain that is not complete up to the root"
    );
}

/// **The fallback location is display-only**, and is not used for the placement of
/// hierarchy-reproducing copy (#1645) (#1819).
///
/// The location built when the origin is not in the chain is an "absolute path starting from the
/// root", so reproducing it under the destination would actually create a meaningless folder
/// `dest\Box\Other\`. That the error of the arm is not only a matter of display is pinned by the
/// actual placement through `TransferSource` — going back to `RelativeLocation::new` makes this
/// fail.
#[test]
fn fallback_location_is_absolute_so_keepdir_transfer_does_not_reproduce_it() {
    use crate::domain::file_system::TransferSource;
    use std::sync::Arc;

    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "elsewhere.txt",
                  "path_collection": {"entries": [
                    {"id": "0", "name": "すべてのファイル"}, {"id": "500", "name": "Other"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("one item returned");
    let rel = item.relative_dir.as_ref().expect("the location is carried");
    assert_eq!(rel.display(), "Box/Other");

    let fs: Arc<dyn crate::domain::file_system::FileSystem> =
        Arc::new(create_test_fs(&server.url()));
    let source = TransferSource::all_from(vec![item.path.clone()], vec![item.name.clone()], &fs)
        .pop()
        .expect("one item")
        .with_rel_dir(Some(rel));
    assert!(
        source.rel_dir.is_empty(),
        "an absolute location is not reproduced under the destination ({:?} is about to be cut)",
        source.rel_dir
    );
}

/// **The name of a pseudo root is not rewritten to `Box`** (#1821).
///
/// The head of a search's absolute location is display-only ([`RelativeLocation::root`]; dropped
/// by `placement_segments`), so the name Box returned is placed as is here. The trash (id `1`) is
/// not the account root (id `0`), so there is nothing to match to `Box`, and matching would be a
/// lie that lets an item in the trash read as "directly under Box". The reason it cannot fall back
/// to `None` (= the location is the origin itself) is the same as #1819.
///
/// This arm is not reached at run time because there is not yet a route that enumerates the trash
/// (`search_page` does not send `trash_content`). It is pinned here as a contract so that the
/// spelling does not split when viewing the trash is added in the future.
#[test]
fn search_location_keeps_box_own_name_for_pseudo_roots_other_than_the_account_root() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "trashed.txt",
                  "path_collection": {"total_count": 1, "entries": [
                    {"id": "1", "name": "ごみ箱"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("one item returned");
    let rel = item
        .relative_dir
        .as_ref()
        .expect("the location is carried (it does not fall back to blank)");
    assert_eq!(
        rel.display(),
        "ごみ箱",
        "a pseudo root other than the account root is shown with Box's own spelling"
    );
    assert_eq!(
        rel.root(),
        Some("ごみ箱"),
        "the head that cannot be split back is outside the segments (= hierarchy-reproducing copy does not create it at the destination)"
    );
    assert!(
        rel.segments().is_empty(),
        "nothing is below the head, so the column is empty ({:?})",
        rel.segments()
    );
}

/// A head that has no name is also kept **as an absolute location** (#1821).
///
/// `BoxParent::name` is `#[serde(default)]`, so it becomes an empty string if the response lacks
/// it. Passing an empty string to [`RelativeLocation::absolute`] makes `root` `None` — that is, it
/// **drops to a relative location** — and if nothing is below the head, the whole location turns
/// into `None` (= "the location is the search origin itself"). Returning that for an item that is
/// not under the origin is worse than a different spelling (#1819).
#[test]
fn search_location_falls_back_to_the_id_when_the_head_has_no_name() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"fields=[^&]*path_collection".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"entries": [
                 {"type": "file", "id": "3", "name": "orphan.txt",
                  "path_collection": {"total_count": 1, "entries": [{"id": "1"}]}}
               ], "total_count": 1, "offset": 0}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("box://99"),
        &SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .unwrap();

    let item = sink.items.first().expect("one item returned");
    let rel = item
        .relative_dir
        .as_ref()
        .expect("the location does not fall back to `None` (= the origin itself)");
    assert_eq!(
        rel.root(),
        Some("1"),
        "a head that cannot name itself is kept as an absolute location even by substituting the id"
    );
}

/// The boundary of the capability declaration. A condition with no word to send and an
/// empty-folder condition are not taken on and are yielded to the recursive scan.
#[test]
fn search_capability_requires_a_needle() {
    let fs = create_test_fs("https://api.box.com/2.0");
    let base = Path::new("box://99");
    assert!(fs.supports_search(base, &SearchQuery::new("report")));
    assert!(fs.supports_search(base, &SearchQuery::parse_omnibar_text("content:needle")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("x empty:folders")));
}

// ─── #1858 Making operations reach a `web_link` (bookmark) ──────────────────────────
//
// A Box id carries no kind, and the endpoints are divided into 3 families: `files` / `folders` /
// `web_links`. The app receives only `box://{id}`, so there is no choice but to try in turn until
// one hits. The following pins, as a pair, **that the operations reach a web_link** and **that
// adding that third family does not increase the round trips for files and folders**. With only
// one of them, a mutation that swaps the order of the families would slip through.

/// The "not in that family" response. The body is not read (the 404 is used only to route by
/// kind).
const ITEM_NOT_FOUND: &str = r#"{"type":"error","status":404,"code":"not_found"}"#;

/// A mock of an arm that returns 404. It is pinned to being hit exactly once.
async fn missing_item_mock(server: &mut Server, method: &str, path: &str) -> mockito::Mock {
    server
        .mock(method, path)
        // A get comes with `?fields=`, and the deletion of a folder with `?recursive=true`. The
        // default matching hits only when there is no query, so it is not asked here, where only
        // the routing by family is looked at.
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body(ITEM_NOT_FOUND)
        .expect(1)
        .create_async()
        .await
}

/// A get goes `folders` → `files` → `web_links` (#1858).
///
/// Measurement 2026-08-24: `GET /web_links/{id}` does **not return** `size` and
/// `content_modified_at` even if they are included in `fields=`. This can be absorbed by the
/// defaults of `BoxEntry` (0 / `None`), and the modified time falls to `modified_at` (#1847) —
/// **using the spelling of the response as is is the premise of this route**, so here a body that
/// lacks both fields, as measured, is returned.
#[tokio::test]
async fn get_metadata_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let folder = missing_item_mock(&mut server, "GET", "/folders/77").await;
    let file = missing_item_mock(&mut server, "GET", "/files/77").await;
    let link = server
        .mock("GET", "/web_links/77")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(
            r#"{"type":"web_link","id":"77","etag":"0","name":"bookmark",
                "modified_at":"2026-08-24T02:30:01-07:00",
                "created_at":"2026-08-24T02:30:01-07:00"}"#,
        )
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://77"))
        .await
        .expect("the metadata of a web_link should be retrievable");

    assert_eq!(item.name, "bookmark");
    assert_eq!(
        item.file_type,
        FileType::File,
        "everything but a folder passes as a File (the same treatment as the listing)"
    );
    assert_eq!(item.size, 0, "a web_link returns no size, so the default 0");
    // 2026-08-24T02:30:01-07:00 = 2026-08-24T09:30:01Z
    assert_eq!(
        item.last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_787_563_801)),
        "content_modified_at is absent, so it should fall to modified_at (#1847)"
    );
    folder.assert_async().await;
    file.assert_async().await;
    link.assert_async().await;
}

/// A rename goes `files` → `folders` → `web_links` (#1858). Measurement 2026-08-24: putting `name`
/// on `PUT /web_links/{id}` gives 200.
#[tokio::test]
async fn rename_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "PUT", "/files/77").await;
    let folder = missing_item_mock(&mut server, "PUT", "/folders/77").await;
    let link = server
        .mock("PUT", "/web_links/77")
        .match_body(Matcher::Json(serde_json::json!({ "name": "renamed" })))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"renamed"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://77"), "renamed", None)
        .await
        .expect("a web_link should be renamable");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// A move goes through the same chain. It reaches a web_link even including the one round trip of
/// `{parent, name}` that a **move under an alternate name** ("Keep both" of #801) sends
/// (measurement 2026-08-24: 200 for `parent` alone and for this form).
#[tokio::test]
async fn move_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "PUT", "/files/77").await;
    let folder = missing_item_mock(&mut server, "PUT", "/folders/77").await;
    let link = server
        .mock("PUT", "/web_links/77")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "42" },
            "name": "moved",
        })))
        .with_status(200)
        .with_body(r#"{"type":"web_link","id":"77","name":"moved"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("box://77"),
            Path::new("box://42"),
            Some("moved"),
            None,
        )
        .await
        .expect("a web_link should be movable");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// A delete goes through the same chain. **`?recursive=true` is attached only to the folder's
/// arm** — it is not dragged onto a kind that has no contents. Measurement 2026-08-24:
/// `DELETE /web_links/{id}` is 204, and afterwards `GET /web_links/{id}/trash` returns
/// `item_status:"trashed"` and a `purged_at` 30 days later = it goes via the trash just like files
/// / folders, so `deletes_permanently()` can stay false.
#[tokio::test]
async fn delete_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "DELETE", "/files/77").await;
    let folder = server
        .mock("DELETE", "/folders/77")
        .match_query(Matcher::UrlEncoded("recursive".into(), "true".into()))
        .with_status(404)
        .with_body(ITEM_NOT_FOUND)
        .expect(1)
        .create_async()
        .await;
    // Look even at there being no query. If `?recursive=true` were dragged along, this would not
    // be hit and it would fail with `PathNotFound` from "404 up to the last family".
    let link = server
        .mock("DELETE", "/web_links/77")
        .match_query(Matcher::Missing)
        .with_status(204)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://77"))
        .await
        .expect("a web_link should be deletable");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// A copy goes through the same chain. Measurement 2026-08-24: `POST /web_links/{id}/copy` with
/// `{parent, name}` gives 201.
///
/// This single test closes the 3 routes of **copy, the temporary name of an overwrite, and
/// duplicate** (every entry point that #1844 counted merges into `copy_one`).
#[tokio::test]
async fn copy_reaches_the_web_link_endpoint() {
    let mut server = Server::new_async().await;
    let file = missing_item_mock(&mut server, "POST", "/files/77/copy").await;
    let folder = missing_item_mock(&mut server, "POST", "/folders/77/copy").await;
    let link = server
        .mock("POST", "/web_links/77/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "42" },
            "name": "copy",
        })))
        .with_status(201)
        .with_body(r#"{"type":"web_link","id":"88","name":"copy"}"#)
        .expect(1)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .copy_one(
            &http!(client, url),
            Path::new("box://77"),
            Path::new("box://42"),
            Some("copy"),
            None,
        )
        .await
        .expect("a web_link should be copyable");

    file.assert_async().await;
    folder.assert_async().await;
    link.assert_async().await;
}

/// **Adding the third family does not increase the round trips for files and folders** (#1858).
///
/// `web_links` is always tried last. A mutation that swaps the order of the families is caught
/// only here — the "reaches" tests above stay green even if the web_link is tried first.
#[tokio::test]
async fn ordinary_items_never_reach_the_web_link_endpoints() {
    let mut server = Server::new_async().await;
    // A get is folders first, and update, delete and copy are files first. Each finishes in one
    // round trip.
    let get = server
        .mock("GET", "/folders/12")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"12","name":"d"}"#)
        .expect(1)
        .create_async()
        .await;
    let put = server
        .mock("PUT", "/files/10")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"renamed"}"#)
        .expect(1)
        .create_async()
        .await;
    let del = server
        .mock("DELETE", "/files/10")
        .with_status(204)
        .expect(1)
        .create_async()
        .await;
    let cp = server
        .mock("POST", "/files/10/copy")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"99","name":"a.txt"}"#)
        .expect(1)
        .create_async()
        .await;
    // If it is hit even once, an ordinary item is paying a round trip for the sake of a rare kind.
    let probes = vec![
        server
            .mock("GET", "/web_links/12")
            .match_query(Matcher::Any)
            .expect(0)
            .create_async()
            .await,
        server
            .mock("PUT", "/web_links/10")
            .expect(0)
            .create_async()
            .await,
        server
            .mock("DELETE", "/web_links/10")
            .expect(0)
            .create_async()
            .await,
        server
            .mock("POST", "/web_links/10/copy")
            .expect(0)
            .create_async()
            .await,
    ];

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let http = http!(client, url);
    provider
        .get_metadata(&http, Path::new("box://12"))
        .await
        .expect("folder metadata");
    provider
        .rename(&http, Path::new("box://10"), "renamed", None)
        .await
        .expect("file rename");
    provider
        .delete_one(&http, Path::new("box://10"))
        .await
        .expect("file deletion");
    provider
        .copy_one(
            &http,
            Path::new("box://10"),
            Path::new("box://42"),
            None,
            None,
        )
        .await
        .expect("file copy");

    get.assert_async().await;
    put.assert_async().await;
    del.assert_async().await;
    cp.assert_async().await;
    for p in probes {
        p.assert_async().await;
    }
}

/// **A 404 up to the last family gives `PathNotFound`** (#1858).
///
/// The last arm used to pass through `check_box_response` and become a `BoxError` carrying Box's
/// raw JSON — a "vanished item" and a "Box-side anomaly" looked the same. Since the continuation
/// is now judged by **whether anything remains**, the `PathNotFound` at the end has substance. If
/// it went back to the form that hard-codes the name of the first family (the spelling from before
/// it grew to 3 families), the 404 of `folders` would not be swallowed and would turn into a
/// `BoxError`.
#[tokio::test]
async fn a_missing_id_reports_path_not_found_after_every_kind() {
    let mut server = Server::new_async().await;
    let mut mocks = Vec::new();
    for kind in ["files", "folders", "web_links"] {
        mocks.push(missing_item_mock(&mut server, "DELETE", &format!("/{kind}/404404")).await);
    }

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let err = provider
        .delete_one(&http!(client, url), Path::new("box://404404"))
        .await
        .expect_err("an id that is in no family should fail");

    assert!(
        matches!(err, crate::domain::error::AppError::PathNotFound(ref p) if p == "box://404404"),
        "PathNotFound carrying `box://{{id}}` if all 3 families are 404: {err:?}"
    );
    for m in mocks {
        m.assert_async().await;
    }
}

// ─── create_file: exclusive creation (#2627) ────────────────────────────────────────

/// A 409 `item_name_in_use` (a same-named item already exists) is `AlreadyExists`.
#[tokio::test]
async fn create_file_maps_item_name_in_use_to_already_exists() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(409)
        .with_body(r#"{"type":"error","status":409,"code":"item_name_in_use","message":"Item with the same name already exists"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let err = BoxProvider::create()
        .create_file(&http!(client, url), Path::new("0"), "a.txt")
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::AlreadyExists(ref n) if n == "a.txt"),
        "{err:?}"
    );
}

/// Another 409 code is not made `AlreadyExists` (it is not mapped merely because the string is
/// contained in the body).
#[tokio::test]
async fn create_file_does_not_map_other_409_to_already_exists() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(409)
        .with_body(
            r#"{"type":"error","status":409,"code":"conflict","message":"x item_name_in_use x"}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let err = BoxProvider::create()
        .create_file(&http!(client, url), Path::new("0"), "a.txt")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::BoxError(_)), "{err:?}");
}

#[test]
fn box_declares_exclusive_create() {
    assert!(BoxProvider::create().supports_exclusive_create());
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

/// An upload whose answer arrives later than the idle limit must still succeed: the upload
/// client has no `read_timeout`, and the request carries its own deadline from the body length.
/// With the listing client (`read_timeout` 1 s) the reply at 2 s would be cut off.
#[test]
fn box_upload_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, r#"{}"#));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let mut writer = fs
            .open_write(Path::new("box://F2"), Some(5), None, None)
            .map_err(|e| e.to_string())?;
        writer.write_all(b"hello").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("Box multipart: the slow reply should be waited for");
}

/// A delete that the server works on for longer than the API client's idle limit must still
/// succeed: it goes through the transfer client with its own overall deadline.
#[test]
fn box_delete_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, "{}"));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let token = fs.get_token().map_err(|e| e.to_string())?;
        let http = fs.http(&token);
        crate::infrastructure::async_utils::block_on_async(
            BoxProvider::create().delete_one(&http, Path::new("box://F1")),
        )
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    });
    result.expect("Box delete: the slow reply should be waited for");
}

/// Likewise for a copy.
#[test]
fn box_copy_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(201, "{}"));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let token = fs.get_token().map_err(|e| e.to_string())?;
        let http = fs.http(&token);
        crate::infrastructure::async_utils::block_on_async(BoxProvider::create().copy_one(
            &http,
            Path::new("box://F1"),
            Path::new("box://D1"),
            None,
            None,
        ))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    });
    result.expect("Box copy: the slow reply should be waited for");
}

/// With a folder on either side nothing of the pair is sent, and the next item is carried (#3423).
/// A request that has no mock fails the transfer, so a temporary name or a deletion shows up as an
/// error.
#[test]
fn an_overwrite_with_a_folder_is_refused_and_the_rest_is_carried() {
    use crate::domain::file_system::FailureDetail;
    let other_kind = FailureDetail::other_kind();
    let unsupported = FailureDetail::of(&AppError::OverwriteUnsupported("x".to_string()));
    for is_move in [false, true] {
        for (source, existing, reason) in [
            ("folder", "file", &other_kind),
            ("file", "folder", &other_kind),
            ("folder", "folder", &unsupported),
        ] {
            let mut server = Server::new();
            let _listing = server
                .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
                .with_status(200)
                .with_body(format!(
                    r#"{{"total_count":1,"offset":0,"limit":1000,"entries":[
                        {{"type":"{existing}","id":"9","name":"x"}}
                    ]}}"#
                ))
                .create();
            // Box looks an id up as a folder first, then as a file.
            let _as_folder = server
                .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
                .with_status(if source == "folder" { 200 } else { 404 })
                .with_body(r#"{"type":"folder","id":"10","name":"x"}"#)
                .create();
            let _as_file = server
                .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
                .with_status(if source == "file" { 200 } else { 404 })
                .with_body(r#"{"type":"file","id":"10","name":"x","size":9}"#)
                .create();
            let _next_as_folder = server
                .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
                .with_status(404)
                .with_body(r#"{"type":"error","status":404}"#)
                .create();
            let (verb, path) = if is_move {
                ("PUT", "/files/11")
            } else {
                ("POST", "/files/11/copy")
            };
            let carried = server
                .mock(verb, path)
                .with_status(200)
                .with_body(r#"{"type":"file","id":"100","name":"ok.txt"}"#)
                .expect(1)
                .create();

            let fs = create_test_fs(&server.url());
            let noop = crate::domain::job_ui::NoopJobUiDelegate;
            let mut conflict = crate::domain::job_ui::ConflictResolver::with_unattended(
                &noop,
                true,
                crate::domain::job_ui::UnattendedPolicy::Overwrite,
            );
            let srcs = [PathBuf::from("box://10"), PathBuf::from("box://11")];
            let names = vec!["x".to_string(), "ok.txt".to_string()];
            let dest = Path::new("0");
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

            let case = format!("{source} onto {existing}, move={is_move}");
            carried.assert();
            let [refused] = conflict.refused() else {
                panic!("{case}: {:?}", conflict.refused());
            };
            assert_eq!(
                (&refused.src, &refused.detail),
                (&srcs[0], reason),
                "{case}"
            );
            assert!(!conflict.overwrote(), "{case}");
        }
    }
}
