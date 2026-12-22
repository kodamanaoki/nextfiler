//! Tests of the pCloud provider / FS (mockito).
//!
//! The FS-level APIs (`collect_directory` / `open_read` / `resolve_virtual_path`) use
//! `block_on_async` internally, so they are not called from inside a `#[tokio::test]` (see the note
//! at the top of `rest_cloud_test_support`). FS-level tests are written as a synchronous `#[test]` +
//! `Server::new()`, and provider-level async operations as `#[tokio::test]` + `Server::new_async()`.
//!
//! **They do not fit the common contract harness (`rest_cloud_test_support::assert_contract` /
//! `assert_api_contract`)** (as of M2). The harness fixes as premises (1) the folder/file ids of a
//! listing being `11` / `22` without a prefix, (2) a listing split into 2 pages, and (3) the
//! success of `create_file` / `copy_one`, but pCloud's ids carry the prefix as `d11` / `f22`, its
//! listing has no paging, and the write operations were not implemented until M3. Here the items
//! the harness looks at are pinned individually in pCloud's spelling.
//! Only [`assert_timestamp_declaration_matches_implementation`], which checks that the declaration
//! and the implementation are a pair, does not depend on the shape of the provider, so it is run
//! as is.

use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    EmptyDirRemoval, FileSystem, FileType, NameEquivalence, TimestampSupport, WritableFileSystem,
    collect_directory,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider};
use crate::infrastructure::rest_cloud_test_support;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use models::{IdKind, extract_id, parse_id};
use std::io::{Read, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

// ─── Common helpers ───────────────────────────────────────────────────────────

fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// A provider with the candidate hosts (base URLs) replaced.
fn provider_with_hosts(hosts: &[String]) -> PCloudProvider {
    let mut provider = PCloudProvider::create();
    provider.hosts = hosts.to_vec();
    provider
}

/// The `CloudHttp` for provider-level tests. `base_url` is not used by pCloud (the provider decides
/// the region), so it may be empty.
macro_rules! http {
    ($client:expr) => {
        CloudHttp {
            client: &$client,
            upload_client: &$client,
            transfer_client: &$client,
            base_url: "",
            token: "dummy_token",
        }
    };
    ($client:expr, $token:expr) => {
        CloudHttp {
            client: &$client,
            upload_client: &$client,
            transfer_client: &$client,
            base_url: "",
            token: $token,
        }
    };
}

/// For FS-level tests. A [`PCloudFileSystem`] with the candidate hosts replaced by the URL of the
/// mockito server.
fn create_test_fs(hosts: &[String]) -> PCloudFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::PCloud);
    let mut fs = PCloudFileSystem::new(auth_service);
    let hosts = hosts.to_vec();
    fs.provider_mut().hosts = hosts;
    fs
}

const INVALID_TOKEN: &str = r#"{"result":2094,"error":"Invalid 'access_token' provided."}"#;

/// A regular expression that matches only `listfolder?folderid={id}&timeformat=timestamp` (without
/// nofiles).
fn listfolder_pattern(folder_id: u64) -> Matcher {
    Matcher::Regex(format!(
        r"^/listfolder\?folderid={folder_id}&timeformat=timestamp$"
    ))
}

/// A regular expression that matches only `listfolder?folderid={id}&nofiles=1&timeformat=timestamp`.
fn listfolder_nofiles_pattern(folder_id: u64) -> Matcher {
    Matcher::Regex(format!(
        r"^/listfolder\?folderid={folder_id}&nofiles=1&timeformat=timestamp$"
    ))
}

fn stat_pattern(file_id: u64) -> Matcher {
    Matcher::Regex(format!(r"^/stat\?fileid={file_id}&timeformat=timestamp$"))
}

const LIST_BODY: &str = r#"{"result":0,"metadata":{
    "id":"d0","name":"/","isfolder":true,"folderid":0,
    "contents":[
        {"id":"d11","name":"docs","isfolder":true,"folderid":11,"parentfolderid":0,
         "modified":1700000100,"created":1700000000},
        {"id":"f22","name":"memo.txt","isfolder":false,"fileid":22,"parentfolderid":0,
         "size":42,"modified":1704193445,"created":1699174923}
    ]}}"#;

fn epoch(secs: u64) -> Option<SystemTime> {
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

// ─── Mapping of errors (HTTP 200 + the result in the body) ────────────────────

/// **Catches a regression that decides by the HTTP status alone.** pCloud returns 200 even on
/// failure and reports a failure only through a non-zero `result` in the body. An implementation
/// that looks only at the status reads this response as a success and turns into a different error
/// (a parse failure) because `metadata` is missing.
#[tokio::test]
async fn result_nonzero_on_http_200_is_error() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("GET", stat_pattern(7))
        .with_status(200)
        .with_body(r#"{"result":2009,"error":"File not found."}"#)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .get_metadata(&http!(client), Path::new("pcloud://f7"))
        .await
        .expect_err("result 2009 is a failure even with HTTP 200");

    assert!(
        matches!(&err, AppError::PathNotFound(p) if p == "pcloud://f7"),
        "2009 should become PathNotFound(pcloud://…) but got {err:?}"
    );
    m.assert_async().await;
}

/// `listfolder` of a nonexistent folderid (2005) is `PathNotFound`.
#[tokio::test]
async fn result_2005_on_listfolder_is_path_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(999))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d999"), None)
        .await
        .expect_err("2005 is a failure");

    assert!(
        matches!(&err, AppError::PathNotFound(p) if p == "pcloud://d999"),
        "2005 should become PathNotFound but got {err:?}"
    );
}

/// A `result` other than authentication and not-found is a `PCloudError` and carries the method
/// name, the code and the message.
#[tokio::test]
async fn other_result_codes_become_pcloud_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":2003,"error":"Access denied. You do not have permissions to perform this operation."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect_err("2003 is a failure");

    match err {
        AppError::PCloudError(m) => {
            assert!(
                m.to_string().contains("listfolder"),
                "should contain the method name: {m}"
            );
            assert!(
                m.to_string().contains("2003"),
                "should contain the code: {m}"
            );
            assert!(
                m.to_string().contains("Access denied"),
                "should contain the message: {m}"
            );
        }
        other => panic!("expected PCloudError: {other:?}"),
    }
}

/// Failures of HTTP itself: 401 is `Unauthorized`, any other non-200 is `PCloudError`.
#[tokio::test]
async fn http_level_failures_are_mapped() {
    let mut server = Server::new_async().await;
    let _unauthorized = server
        .mock("GET", listfolder_pattern(1))
        .with_status(401)
        .with_body("nope")
        .create_async()
        .await;
    let _server_error = server
        .mock("GET", listfolder_pattern(2))
        .with_status(500)
        .with_body("boom")
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("401");
    assert!(matches!(err, AppError::Unauthorized), "{err:?}");

    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d2"), None)
        .await
        .expect_err("500");
    assert!(
        matches!(&err, AppError::PCloudError(m) if m.to_string().contains("500")),
        "{err:?}"
    );
}

// ─── Region resolution ────────────────────────────────────────────────────────

/// If candidate 1 gives 2094 (wrong region) the next step is candidate 2, and **after resolution
/// requests go only to candidate 2**. The mock of candidate 1 is watched with `expect(1)` (only the
/// first call).
#[tokio::test]
async fn region_falls_back_to_second_host_on_2094() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    for round in 1..=2 {
        let (items, next) = provider
            .list_page(&http!(client), Path::new("pcloud://d0"), None)
            .await
            .unwrap_or_else(|e| panic!("list_page of round {round} should succeed: {e:?}"));
        assert_eq!(items.len(), 2, "round {round}");
        assert_eq!(next, None);
    }

    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

/// The resolved cache is **per token**. Another token is unresolved, so it tries again from
/// candidate 1.
#[tokio::test]
async fn region_cache_is_per_token() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // token_a: candidate 1 gives 2094 and candidate 2 succeeds. token_b: candidate 1 succeeds.
    let _a1 = first
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_a")
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .create_async()
        .await;
    let _b1 = first
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_b")
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;
    let _a2 = second
        .mock("GET", listfolder_pattern(0))
        .match_header("authorization", "Bearer token_a")
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    provider
        .list_page(&http!(client, "token_a"), Path::new("d0"), None)
        .await
        .expect("token_a succeeds on candidate 2");
    provider
        .list_page(&http!(client, "token_b"), Path::new("d0"), None)
        .await
        .expect("token_b succeeds on candidate 1 (does not carry over the resolution of token_a)");
    _b1.assert_async().await;
}

/// If every candidate gives 2094 the result is `Unauthorized` (the token is really invalid).
#[tokio::test]
async fn both_regions_2094_is_unauthorized() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect_err("every candidate gives 2094");

    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

/// If the resolved host returns 2094 the result is `Unauthorized`. **It does not retry on the
/// other candidates** (authentication no longer passing on the resolved host means the token has
/// expired, not that the region is wrong).
#[tokio::test]
async fn cached_host_2094_is_unauthorized_without_reprobe() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // The first call (folderid=0) succeeds on candidate 1 and the region is resolved to candidate 1.
    let ok = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;
    // On the second call (folderid=1) the resolved candidate 1 returns 2094.
    let revoked = first
        .mock("GET", listfolder_pattern(1))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    // Candidate 2 must never be hit.
    let untouched = second
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(0)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("the first call succeeds");
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("2094 from the resolved host");

    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
    ok.assert_async().await;
    revoked.assert_async().await;
    untouched.assert_async().await;
}

/// "Log in required" (1000) is also treated as an authentication failure (`Unauthorized` on a
/// resolved host).
#[tokio::test]
async fn cached_host_login_required_is_unauthorized() {
    let mut server = Server::new_async().await;
    let _ok = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;
    let _revoked = server
        .mock("GET", listfolder_pattern(1))
        .with_status(200)
        .with_body(r#"{"result":1000,"error":"Log in required."}"#)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("the first call succeeds");
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://d1"), None)
        .await
        .expect_err("1000");
    assert!(matches!(err, AppError::Unauthorized), "{err:?}");
}

// ─── Reads ────────────────────────────────────────────────────────────────────

/// The `d` / `f` ids become `pcloud://d…` / `pcloud://f…`, and the size, modification time (Unix
/// seconds) and folder discrimination are carried. There is no paging, so the cursor is always
/// `None`.
#[tokio::test]
async fn list_page_maps_folders_and_files() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let (items, next) = provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[0].path, Path::new("pcloud://d11"));
    assert_eq!(items[0].size, 0);
    assert_eq!(items[0].last_modified, epoch(1_700_000_100));

    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].path, Path::new("pcloud://f22"));
    assert_eq!(items[1].size, 42);
    assert_eq!(items[1].last_modified, epoch(1_704_193_445));
    assert_eq!(items[1].created, epoch(1_699_174_923));
    assert_ne!(
        items[1].created, items[1].last_modified,
        "the creation time and the modification time are read separately"
    );
    assert_eq!(next, None, "no paging: the cursor is always None");
}

/// The parent folder gives the same listing whether it is `pcloud://d…` or a bare `d…` (via
/// navigation).
#[tokio::test]
async fn list_page_accepts_bare_and_schemed_ids() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    for parent in ["pcloud://d0", "d0"] {
        provider
            .list_page(&http!(client), Path::new(parent), None)
            .await
            .unwrap_or_else(|e| panic!("{parent}: {e:?}"));
    }
    m.assert_async().await;
}

/// Trying to list a file's id sends no request and gives `PathNotFound` (the kind is known from the
/// id prefix).
#[tokio::test]
async fn list_page_on_a_file_id_does_not_call_the_api() {
    let mut server = Server::new_async().await;
    let untouched = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(0)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .list_page(&http!(client), Path::new("pcloud://f22"), None)
        .await
        .expect_err("a file id cannot be listed");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    untouched.assert_async().await;
}

/// `get_metadata`: `stat` for a file (`f`), `listfolder` with `nofiles=1` for a folder (`d`). The
/// name of the root (`"/"` in pCloud) is aligned to the app's spelling.
#[tokio::test]
async fn get_metadata_uses_stat_for_files_and_listfolder_for_folders() {
    let mut server = Server::new_async().await;
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"f22","name":"memo.txt","isfolder":false,
                "fileid":22,"parentfolderid":0,"size":42,"modified":1704193445,"created":1699174923}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("GET", listfolder_nofiles_pattern(11))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d11","name":"docs","isfolder":true,
                "folderid":11,"parentfolderid":0,"modified":1700000100,"created":1700000000}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let root = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0}}"#)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();

    let file = provider
        .get_metadata(&http!(client), Path::new("pcloud://f22"))
        .await
        .expect("stat");
    assert_eq!(file.name, "memo.txt");
    assert_eq!(file.file_type, FileType::File);
    assert_eq!(file.size, 42);

    let dir = provider
        .get_metadata(&http!(client), Path::new("d11"))
        .await
        .expect("listfolder nofiles");
    assert_eq!(dir.name, "docs");
    assert_eq!(dir.file_type, FileType::Directory);
    assert_eq!(dir.path, Path::new("pcloud://d11"));

    let root_item = provider
        .get_metadata(&http!(client), Path::new("pcloud://d0"))
        .await
        .expect("root");
    assert_eq!(
        root_item.name, "pCloud",
        "the root name `/` is aligned to the app's spelling"
    );

    stat.assert_async().await;
    folder.assert_async().await;
    root.assert_async().await;
}

// ─── Name equivalence and conflict detection ──────────────────────────────────

/// pCloud lets `a.txt` and `A.TXT` coexist in the same folder (measurement 2026-10-20), so name
/// equivalence distinguishes case.
#[test]
fn name_equivalence_is_exact() {
    let provider = PCloudProvider::create();
    assert_eq!(provider.name_equivalence(), NameEquivalence::Exact);
    let eq = provider.name_equivalence();
    assert_ne!(eq.name_key("a.txt"), eq.name_key("A.TXT"));
    assert_ne!(eq.name_key("dirA"), eq.name_key("DIRA"));
    assert_eq!(eq.name_key("a.txt"), eq.name_key("a.txt"));
}

/// Looking for `a.txt` when only `A.TXT` exists gives `None`. If this regressed to a
/// case-insensitive match, it would find a conflict that does not exist, show the "overwrite
/// confirmation", and crush a name that should be able to coexist.
#[tokio::test]
async fn find_existing_is_case_sensitive() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", listfolder_pattern(5))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d5","name":"w","isfolder":true,"folderid":5,
            "contents":[
              {"id":"f100","name":"A.TXT","isfolder":false,"fileid":100,"size":1},
              {"id":"d101","name":"DIRA","isfolder":true,"folderid":101}
            ]}}"#,
        )
        .create_async()
        .await;

    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let http = http!(client);
    let dir = Path::new("pcloud://d5");

    assert!(
        provider
            .find_existing(&http, dir, "a.txt")
            .await
            .expect("find")
            .is_none(),
        "`a.txt` and `A.TXT` are different names"
    );
    assert!(
        provider
            .find_existing(&http, dir, "dira")
            .await
            .expect("find")
            .is_none(),
        "`dira` and `DIRA` are different names"
    );
    let hit = provider
        .find_existing(&http, dir, "A.TXT")
        .await
        .expect("find")
        .expect("an exact match is found");
    assert_eq!(hit.path, Path::new("pcloud://f100"));
}

/// Sameness is decided by id (ids with `pcloud://` and bare ids are mixed).
#[test]
fn is_same_item_compares_ids_not_spelling() {
    let provider = PCloudProvider::create();
    assert!(provider.is_same_item(Path::new("pcloud://f1"), Path::new("f1")));
    assert!(!provider.is_same_item(Path::new("pcloud://f1"), Path::new("pcloud://f2")));
    // Even with the same number, a different kind is a different item (folder 1 and file 1).
    assert!(!provider.is_same_item(Path::new("pcloud://d1"), Path::new("pcloud://f1")));
}

#[test]
fn item_name_prefers_carried_names_and_duplicate_parent_is_dest_dir() {
    let provider = PCloudProvider::create();
    let names = vec!["report.txt".to_string()];
    assert_eq!(
        provider.item_name(Path::new("pcloud://f9"), Some(&names), 0),
        "report.txt"
    );
    assert_eq!(provider.item_name(Path::new("pcloud://f9"), None, 0), "f9");
    let dest = Path::new("pcloud://d4");
    assert_eq!(
        provider.duplicate_parent(Path::new("pcloud://f9"), dest),
        dest
    );
}

// ─── Building and splitting ids ───────────────────────────────────────────────

#[test]
fn id_helpers_round_trip() {
    assert_eq!(extract_id(Path::new("pcloud://d12")), "d12");
    assert_eq!(extract_id(Path::new("d12")), "d12", "a bare id is a no-op");
    assert_eq!(parse_id("d0"), Some((IdKind::Folder, 0)));
    assert_eq!(parse_id("f456"), Some((IdKind::File, 456)));
    assert_eq!(
        parse_id("456"),
        None,
        "an id without a prefix has an unknown kind"
    );
    assert_eq!(parse_id("dabc"), None);
    assert_eq!(parse_id("d"), None);
    assert_eq!(parse_id(""), None);
    assert_eq!(models::format_id(IdKind::Folder, 7), "d7");
    assert_eq!(models::format_id(IdKind::File, 7), "f7");
}

// ─── Download (getfilelink) ───────────────────────────────────────────────────

/// Fetches the content with GET to the hosts/path of `getfilelink` **without an authentication
/// header**. (`getfilelink` itself carries the Bearer. The Bearer is not attached when sending to
/// the signed URL.)
#[test]
fn open_read_follows_getfilelink() {
    let mut server = Server::new();
    let link_body = format!(
        r#"{{"result":0,"hosts":["{}"],"path":"/dl/abc","expires":"Tue, 20 Oct 2026 12:00:00 +0000"}}"#,
        server.url()
    );
    let link = server
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(link_body)
        .expect(1)
        .create();
    let body = server
        .mock("GET", "/dl/abc")
        .match_header("authorization", Matcher::Missing)
        .with_status(200)
        .with_body("hello pcloud")
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut reader = fs
        .open_read(Path::new("pcloud://f22"))
        .expect("open_read should follow getfilelink");
    let mut text = String::new();
    reader.read_to_string(&mut text).expect("read body");

    assert_eq!(text, "hello pcloud");
    link.assert();
    body.assert();
}

/// The synchronous `open_read` too resolves an unresolved region before sending `getfilelink`
/// (candidate 1 gives 2094 → candidate 2 succeeds).
#[test]
fn open_read_resolves_region_when_unresolved() {
    let mut first = Server::new();
    let mut second = Server::new();
    let miss = first
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create();
    let link_body = format!(
        r#"{{"result":0,"hosts":["{}"],"path":"/dl/xyz"}}"#,
        second.url()
    );
    let link = second
        .mock(
            "GET",
            Matcher::Regex(r"^/getfilelink\?fileid=22$".to_string()),
        )
        .with_status(200)
        .with_body(link_body)
        .expect(1)
        .create();
    let body = second
        .mock("GET", "/dl/xyz")
        .with_status(200)
        .with_body("eu")
        .create();

    let fs = create_test_fs(&[first.url(), second.url()]);
    let mut text = String::new();
    fs.open_read(Path::new("pcloud://f22"))
        .expect("open_read")
        .read_to_string(&mut text)
        .expect("read");

    assert_eq!(text, "eu");
    miss.assert();
    link.assert();
    body.assert();
}

/// A folder id cannot be read (`PathNotFound` without sending a request).
#[test]
fn open_read_on_a_folder_id_is_path_not_found() {
    let mut server = Server::new();
    let untouched = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&[server.url()]);
    let err = fs
        .open_read(Path::new("pcloud://d3"))
        .err()
        .expect("a folder cannot be opened with open_read");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    untouched.assert();
}

// ─── FS level (all-entry collection) ──────────────────────────────────────────

/// All-entry collection through the FS: one `listfolder` without paging gathers every entry.
#[test]
fn collect_directory_reads_all_children_in_one_call() {
    let mut server = Server::new();
    let m = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let items = collect_directory(&fs, Path::new("pcloud://d0")).expect("collect");
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["docs", "memo.txt"]
    );
    m.assert();
}

/// Through the FS too, a nonexistent folderid (2005) arrives as `PathNotFound`.
#[test]
fn collect_directory_on_missing_folder_is_path_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", listfolder_pattern(404))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create();
    let fs = create_test_fs(&[server.url()]);
    let err = collect_directory(&fs, Path::new("pcloud://d404")).expect_err("2005");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

// ─── resolve_virtual_path ─────────────────────────────────────────────────────

/// A single-segment path is completed with the ancestor chain by following `parentfolderid` up to
/// the root. The spelling of the root is the app's `pCloud`, not pCloud's `"/"`.
#[test]
fn resolve_virtual_path_walks_parentfolderid() {
    let mut server = Server::new();
    // File f9 → parent d300 → parent d200 → parent d0 (the root).
    let file = server
        .mock("GET", stat_pattern(9))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"f9","name":"memo.txt","isfolder":false,
                "fileid":9,"parentfolderid":300}}"#,
        )
        .expect(1)
        .create();
    let d300 = server
        .mock("GET", listfolder_nofiles_pattern(300))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d300","name":"reports","isfolder":true,
                "folderid":300,"parentfolderid":200}}"#,
        )
        .expect(1)
        .create();
    let d200 = server
        .mock("GET", listfolder_nofiles_pattern(200))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d200","name":"work","isfolder":true,
                "folderid":200,"parentfolderid":0}}"#,
        )
        .expect(1)
        .create();
    // The root (d0) is not looked up.
    let root = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0}}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let resolved = fs.resolve_virtual_path(VirtualPath::PCloud {
        segments: vec![("f9".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::PCloud { segments } => assert_eq!(
            segments,
            vec![
                ("d0".to_string(), "pCloud".to_string()),
                ("d200".to_string(), "work".to_string()),
                ("d300".to_string(), "reports".to_string()),
                ("f9".to_string(), "memo.txt".to_string()),
            ]
        ),
        other => panic!("expected PCloud variant, got {other:?}"),
    }
    file.assert();
    d300.assert();
    d200.assert();
    root.assert();
}

/// For the root itself, multiple segments (already completed) and a fetch failure, the input is
/// returned as is.
#[test]
fn resolve_virtual_path_leaves_unresolvable_input_untouched() {
    let mut server = Server::new();
    let untouched = server
        .mock("GET", listfolder_nofiles_pattern(0))
        .with_status(200)
        .expect(0)
        .create();
    let _gone = server
        .mock("GET", listfolder_nofiles_pattern(77))
        .with_status(200)
        .with_body(r#"{"result":2005,"error":"Directory does not exist."}"#)
        .create();
    let fs = create_test_fs(&[server.url()]);

    let root = VirtualPath::PCloud {
        segments: vec![("d0".to_string(), "pCloud".to_string())],
    };
    assert_eq!(fs.resolve_virtual_path(root.clone()), root);

    let chain = VirtualPath::PCloud {
        segments: vec![
            ("d0".to_string(), "pCloud".to_string()),
            ("d5".to_string(), "x".to_string()),
        ],
    };
    assert_eq!(fs.resolve_virtual_path(chain.clone()), chain);

    let missing = VirtualPath::PCloud {
        segments: vec![("d77".to_string(), String::new())],
    };
    let resolved = fs.resolve_virtual_path(missing.clone());
    assert!(
        matches!(&resolved, VirtualPath::PCloud { segments } if segments.len() == 1 && segments[0].0 == "d77"),
        "on a fetch failure no chain that starts midway is built and the input is kept: {resolved:?}"
    );

    // Other variants pass through.
    let physical = VirtualPath::Physical(std::path::PathBuf::from(r"C:\tmp"));
    assert_eq!(fs.resolve_virtual_path(physical.clone()), physical);
    untouched.assert();
}

// ─── Declaration/implementation pairing and writes (provisional until M3) ─────

/// The declaration of `timestamp_change_support()` and the implementation of
/// `update_modified_time` are a pair. pCloud's declaration is `None` (the default), so it returns
/// `Unsupported` and pays not a single round trip.
#[tokio::test]
async fn timestamp_declaration_matches_implementation() {
    rest_cloud_test_support::assert_timestamp_declaration_matches_implementation::<PCloudProvider>(
        "pCloud",
        Path::new("pcloud://f10"),
    )
    .await;
}

/// The default candidates are `PCLOUD_API_HOSTS` (with `https://`), and `base_url()` is empty (no
/// pin).
#[test]
fn default_hosts_are_the_two_regions_with_https() {
    let provider = PCloudProvider::create();
    assert_eq!(
        provider.hosts,
        vec![
            "https://api.pcloud.com".to_string(),
            "https://eapi.pcloud.com".to_string()
        ]
    );
    // `base_url()` is empty (i.e. no pin). The region is decided per token by `api_call`.
    assert_eq!(provider.base_url(), "");
}

// ─── M3: write operations ─────────────────────────────────────────────────────

const OK: &str = r#"{"result":0}"#;

/// Matches only a request to `/{method}?…` whose query contains **all** of `parts` (`k=v`).
fn call(method: &str, parts: &[&str]) -> Matcher {
    let mut all = vec![Matcher::Regex(format!(r"^/{method}\?"))];
    for part in parts {
        all.push(Matcher::Regex(format!(r"[?&]{}(&|$)", regex::escape(part))));
    }
    Matcher::AllOf(all)
}

fn file_meta(file_id: u64, parent: u64, name: &str) -> String {
    format!(
        r#"{{"result":0,"metadata":{{"id":"f{file_id}","name":"{name}","isfolder":false,
        "fileid":{file_id},"parentfolderid":{parent},"size":5,"modified":1704193445,"created":1699174923}}}}"#
    )
}

fn upload_body(file_id: u64, parent: u64, name: &str) -> String {
    format!(
        r#"{{"result":0,"fileids":[{file_id}],"metadata":[{{"id":"f{file_id}","name":"{name}",
        "isfolder":false,"fileid":{file_id},"parentfolderid":{parent},"size":0}}]}}"#
    )
}

/// Preparation for the provider-level tests of writes.
async fn write_fixture() -> (mockito::ServerGuard, PCloudProvider, reqwest::Client) {
    let server = Server::new_async().await;
    let provider = provider_with_hosts(&[server.url()]);
    (server, provider, client())
}

/// **Catches a regression that overwrites silently.** `renamefile` silently overwrites an existing
/// file of the same name without `noover=1` (`deletedfileid` in the response; measurement
/// 2026-10-20). It is attached for both files and folders.
#[tokio::test]
async fn rename_sends_noover() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock(
            "GET",
            call("renamefile", &["fileid=5", "toname=b.txt", "noover=1"]),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock(
            "GET",
            call(
                "renamefolder",
                &["folderid=8", "toname=new%20dir", "noover=1"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    provider
        .rename(&http, Path::new("pcloud://f5"), "b.txt", None)
        .await
        .expect("file rename");
    provider
        .rename(&http, Path::new("pcloud://d8"), "new dir", None)
        .await
        .expect("folder rename");
    file.assert_async().await;
    folder.assert_async().await;
}

/// Move is the same: `noover=1` on `renamefile` / `renamefolder` with `tofolderid`.
#[tokio::test]
async fn move_sends_noover() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock(
            "GET",
            call(
                "renamefile",
                &["fileid=5", "tofolderid=9", "noover=1", "toname=c.txt"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock(
            "GET",
            call("renamefolder", &["folderid=8", "tofolderid=9", "noover=1"]),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    provider
        .move_one(
            &http,
            Path::new("pcloud://f5"),
            Path::new("pcloud://d9"),
            Some("c.txt"),
            None,
        )
        .await
        .expect("file move");
    provider
        .move_one(&http, Path::new("pcloud://d8"), Path::new("d9"), None, None)
        .await
        .expect("folder move");
    file.assert_async().await;
    folder.assert_async().await;
}

/// 2004 (exists) becomes `AppError::AlreadyExists`, the same as Box's `item_name_in_use` and
/// Dropbox's `path/conflict`, and what it carries is the **name** that conflicted. In all of
/// rename, move, copy and folder creation.
#[tokio::test]
async fn rename_conflict_2004_maps_to_existing_error() {
    let (mut server, provider, client) = write_fixture().await;
    let _m = server
        .mock("GET", Matcher::Any)
        .with_status(200)
        .with_body(r#"{"result":2004,"error":"File or folder already exists."}"#)
        .create_async()
        .await;

    let http = http!(client);
    let f = Path::new("pcloud://f5");
    let d = Path::new("pcloud://d9");
    let is_existing = |r: Result<(), AppError>, name: &str| {
        assert!(
            matches!(&r, Err(AppError::AlreadyExists(n)) if n == name),
            "expected AlreadyExists({name}): {r:?}"
        );
    };
    is_existing(provider.rename(&http, f, "b.txt", None).await, "b.txt");
    is_existing(provider.rename(&http, d, "dir", None).await, "dir");
    is_existing(
        provider.move_one(&http, f, d, Some("m.txt"), None).await,
        "m.txt",
    );
    is_existing(
        provider.copy_one(&http, f, d, Some("c.txt"), None).await,
        "c.txt",
    );
    let created = provider.create_dir(&http, d, "made").await;
    assert!(
        matches!(&created, Err(AppError::AlreadyExists(n)) if n == "made"),
        "{created:?}"
    );
}

/// `copyfile` carries `noover=1` (without it, it overwrites). `mtime=<Unix seconds>` if `modified`
/// is given, `toname` if `new_name` is given. If `modified` is absent, `mtime` is not sent.
#[tokio::test]
async fn copy_file_sends_noover_and_mtime() {
    let (mut server, provider, client) = write_fixture().await;
    let with_mtime = server
        .mock(
            "GET",
            call(
                "copyfile",
                &[
                    "fileid=5",
                    "tofolderid=9",
                    "noover=1",
                    "toname=c.txt",
                    "mtime=981173106",
                ],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let without_mtime = server
        .mock(
            "GET",
            // An exact match that does not contain `mtime` (it is not sent if `modified` is absent).
            Matcher::Regex(r"^/copyfile\?fileid=6&tofolderid=9&noover=1$".to_string()),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;

    let http = http!(client);
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    provider
        .copy_one(
            &http,
            Path::new("pcloud://f5"),
            Path::new("pcloud://d9"),
            Some("c.txt"),
            Some(when),
        )
        .await
        .expect("copy with mtime");
    provider
        .copy_one(&http, Path::new("pcloud://f6"), Path::new("d9"), None, None)
        .await
        .expect("copy without mtime");
    with_mtime.assert_async().await;
    without_mtime.assert_async().await;

    // Folders are not accepted (`copies_folders()` is false and the common layer substitutes the
    // creation of a container plus one-by-one copies).
    let err = provider
        .copy_one(&http, Path::new("pcloud://d5"), Path::new("d9"), None, None)
        .await
        .expect_err("folder copy");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");
    assert!(!provider.copies_folders());
}

/// A folder copy **does not use** `copyfolder` (which ignores `toname` and merges the contents when
/// a folder of the same name exists) but creates a container with `createfolder` and carries the
/// children one by one with `copyfile`.
#[test]
fn copy_folder_uses_tree_copy_not_copyfolder() {
    let mut server = Server::new();
    // Listing of the destination (d0): no conflict.
    let _dest = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0,"contents":[]}}"#)
        .create();
    // The metadata of the source (folder discrimination).
    let _src_meta = server
        .mock("GET", listfolder_nofiles_pattern(10))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d10","name":"proj","isfolder":true,"folderid":10,
            "parentfolderid":0,"modified":1700000100}}"#,
        )
        .create();
    // Under the source: one file.
    let _src_children = server
        .mock("GET", listfolder_pattern(10))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d10","name":"proj","isfolder":true,"folderid":10,
            "contents":[{"id":"f20","name":"a.txt","isfolder":false,"fileid":20,"size":3,
                         "modified":1704193445,"created":1699174923}]}}"#,
        )
        .create();
    let create = server
        .mock("GET", call("createfolder", &["folderid=0", "name=proj"]))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d50","name":"proj","isfolder":true,"folderid":50,
            "parentfolderid":0}}"#,
        )
        .expect(1)
        .create();
    let copy_file = server
        .mock(
            "GET",
            call(
                "copyfile",
                &["fileid=20", "tofolderid=50", "noover=1", "mtime=1704193445"],
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create();
    let copyfolder = server
        .mock("GET", Matcher::Regex(r"^/copyfolder".to_string()))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["proj".to_string()];
    fs.copy_items(
        &[PathBuf::from("pcloud://d10")],
        Some(&names),
        None,
        Path::new("pcloud://d0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("folder copy");

    create.assert();
    copy_file.assert();
    copyfolder.assert();
}

/// `create_file` **does not change an existing file**. `uploadfile` overwrites keeping the same
/// fileid when a file of the same name exists, so it sidesteps to another name with
/// `renameifexists=1` and, if it landed under another name, cleans up and returns `AlreadyExists`.
#[tokio::test]
async fn create_file_is_exclusive() {
    let (mut server, provider, client) = write_fixture().await;
    assert!(provider.supports_exclusive_create());
    assert!(provider.requires_create_before_write());

    let created = server
        .mock(
            "POST",
            call(
                "uploadfile",
                &[
                    "folderid=3",
                    "filename=new.txt",
                    "nopartial=1",
                    "renameifexists=1",
                ],
            ),
        )
        .with_status(200)
        .with_body(upload_body(77, 3, "new.txt"))
        .expect(1)
        .create_async()
        .await;
    // A name that already exists: pCloud creates a separate file as `taken (2).txt`.
    let renamed = server
        .mock(
            "POST",
            call("uploadfile", &["folderid=3", "filename=taken.txt"]),
        )
        .with_status(200)
        .with_body(upload_body(78, 3, "taken (2).txt"))
        .expect(1)
        .create_async()
        .await;
    let cleanup = server
        .mock("GET", call("deletefile", &["fileid=78"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    // The one with the name that succeeded is not cleaned up.
    let no_cleanup = server
        .mock("GET", call("deletefile", &["fileid=77"]))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let http = http!(client);
    let path = provider
        .create_file(&http, Path::new("pcloud://d3"), "new.txt")
        .await
        .expect("fresh name");
    assert_eq!(path, Path::new("pcloud://f77"));

    let err = provider
        .create_file(&http, Path::new("pcloud://d3"), "taken.txt")
        .await
        .expect_err("an existing name");
    assert!(
        matches!(&err, AppError::AlreadyExists(n) if n == "taken.txt"),
        "{err:?}"
    );
    created.assert_async().await;
    renamed.assert_async().await;
    cleanup.assert_async().await;
    no_cleanup.assert_async().await;
}

/// Creating 0 bytes is **not sent with PUT** but with a multipart POST that has an empty file part.
///
/// A zero-length `PUT uploadfile` makes the server not respond for about 2 minutes (measured
/// 2026-10-20; creating a new file froze for 2 minutes during in-app verification, and the
/// subsequent pCloud jobs were kept waiting in the meantime). The name used is the `filename` of
/// the file part (the `filename` in the query is ignored; measurement), so it must be put there.
/// The length is set explicitly (reqwest may not attach a length header to the body; #1077 /
/// #1080).
#[tokio::test]
async fn upload_zero_bytes_uses_multipart_post_not_put() {
    let (mut server, provider, client) = write_fixture().await;
    let (_, form) = super::provider::empty_upload_form("z.txt");
    let post = server
        .mock("POST", call("uploadfile", &["renameifexists=1"]))
        .match_header(
            "content-type",
            Matcher::Regex(r"^multipart/form-data; boundary=".to_string()),
        )
        .match_header("content-length", form.len().to_string().as_str())
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Regex(
            r#"Content-Disposition: form-data; name="file"; filename="z\.txt"\r\n"#.to_string(),
        ))
        .with_status(200)
        .with_body(upload_body(1, 0, "z.txt"))
        .expect(1)
        .create_async()
        .await;
    let put = server
        .mock("PUT", Matcher::Regex(r"^/uploadfile".to_string()))
        .expect(0)
        .create_async()
        .await;
    provider
        .create_file(&http!(client), Path::new("pcloud://d0"), "z.txt")
        .await
        .expect("create_file");
    post.assert_async().await;
    put.assert_async().await;
}

/// A write that overwrites an existing file with 0 bytes is also a multipart POST rather than a
/// PUT (an overwrite onto the same fileid; `renameifexists` is not attached).
#[test]
fn open_write_of_zero_bytes_uses_multipart_post() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .create();
    let post = server
        .mock(
            "POST",
            Matcher::Regex(
                r"^/uploadfile\?folderid=300&filename=memo\.txt&nopartial=1$".to_string(),
            ),
        )
        .match_body(Matcher::Regex(r#"filename="memo\.txt""#.to_string()))
        .with_status(200)
        .with_body(upload_body(22, 300, "memo.txt"))
        .expect(1)
        .create();
    let put = server
        .mock("PUT", Matcher::Regex(r"^/uploadfile".to_string()))
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut writer = fs
        .as_writable()
        .expect("writable")
        .open_write(Path::new("pcloud://f22"), Some(0), None, None)
        .expect("open_write");
    writer.flush().expect("flush");
    post.assert();
    put.assert();
}

/// The multipart body of an empty file: the shape of the delimiter, the file part and the
/// terminator, and the encoding of `"` / line breaks in the name.
#[test]
fn empty_upload_form_has_one_empty_file_part() {
    let (content_type, form) = super::provider::empty_upload_form("a\"b\r\nc.txt");
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("boundary");
    let body = String::from_utf8(form).expect("utf-8");
    assert_eq!(
        body,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"a%22b%0D%0Ac.txt\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n\
             --{boundary}--\r\n"
        )
    );
}

/// A write to an existing file gets the parent and name with `stat` and sends the raw bytes
/// **with a length** by `PUT uploadfile?folderid=<parent>&filename=<name>` (`renameifexists` is not
/// attached, i.e. an overwrite onto the same fileid). The progress is the number of bytes sent.
#[test]
fn open_write_overwrites_same_fileid_in_parent() {
    let mut server = Server::new();
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .expect(1)
        .create();
    let body = b"hello pcloud".to_vec();
    let upload = server
        .mock(
            "PUT",
            // An exact match that does not contain `renameifexists` (an overwrite onto the same fileid).
            Matcher::Regex(
                r"^/uploadfile\?folderid=300&filename=memo\.txt&nopartial=1$".to_string(),
            ),
        )
        .match_header("content-length", body.len().to_string().as_str())
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Exact(String::from_utf8(body.clone()).unwrap()))
        .with_status(200)
        .with_body(upload_body(22, 300, "memo.txt"))
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let progress = Arc::new(AtomicU64::new(0));
    let seen = progress.clone();
    let callback: Arc<dyn Fn(u64) + Send + Sync> =
        Arc::new(move |sent| seen.store(sent, Ordering::SeqCst));
    let mut writer = fs
        .open_write(
            Path::new("pcloud://f22"),
            Some(body.len() as u64),
            Some(callback),
            None,
        )
        .expect("open_write");
    // Even when written in small pieces it becomes a single PUT.
    writer.write_all(&body[..5]).unwrap();
    writer.write_all(&body[5..]).unwrap();
    assert_eq!(
        progress.load(Ordering::SeqCst),
        0,
        "sending does not start until flush"
    );
    writer.flush().expect("flush uploads");

    assert_eq!(progress.load(Ordering::SeqCst), body.len() as u64);
    stat.assert();
    upload.assert();
}

/// Even when the body spans several chunks, `Content-Length` is the whole length (it does not
/// become chunked transfer).
#[test]
fn upload_put_has_content_length() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(5))
        .with_status(200)
        .with_body(file_meta(5, 1, "big.bin"))
        .create();
    let payload = vec![7u8; 200 * 1024 + 3];
    let upload = server
        .mock(
            "PUT",
            call("uploadfile", &["folderid=1", "filename=big.bin"]),
        )
        .match_header("content-length", payload.len().to_string().as_str())
        .match_header("transfer-encoding", Matcher::Missing)
        .with_status(200)
        .with_body(upload_body(5, 1, "big.bin"))
        .expect(1)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let mut writer = fs
        .open_write(Path::new("f5"), None, None, None)
        .expect("open_write");
    writer.write_all(&payload).unwrap();
    writer.flush().expect("flush");
    upload.assert();
}

/// If canceled midway through a write, it is interrupted without sending (nothing is sent on `Drop`
/// either).
#[test]
fn open_write_cancel_never_uploads() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(5))
        .with_status(200)
        .with_body(file_meta(5, 1, "c.bin"))
        .create();
    let upload = server
        .mock("PUT", Matcher::Any)
        .with_status(200)
        .with_body(upload_body(5, 1, "c.bin"))
        .expect(0)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut writer = fs
        .open_write(Path::new("f5"), None, None, Some(cancel.clone()))
        .expect("open_write");
    writer.write_all(b"abc").unwrap();
    cancel.store(true, Ordering::SeqCst);
    assert!(
        writer.write_all(b"def").is_err(),
        "a write after cancellation fails"
    );
    let _ = writer.flush();
    drop(writer);
    // A writer that is discarded without a flush does not send either.
    let dropped = fs
        .open_write(Path::new("f5"), None, None, None)
        .expect("open_write");
    drop(dropped);
    upload.assert();
}

/// The error of a write after the cancel flag is raised keeps the kind it always had and carries
/// the catalog key instead of an English sentence.
#[test]
fn cancelled_pcloud_upload_keeps_its_kind_and_key() {
    let mut server = Server::new();
    let _stat = server
        .mock("GET", stat_pattern(5))
        .with_status(200)
        .with_body(file_meta(5, 1, "c.bin"))
        .create();

    let fs = create_test_fs(&[server.url()]);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut writer = fs
        .open_write(Path::new("f5"), None, None, Some(cancel.clone()))
        .expect("open_write");
    cancel.store(true, Ordering::SeqCst);
    let err = writer
        .write_all(b"abc")
        .expect_err("a write after cancellation fails");
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert_eq!(
        err.to_string(),
        crate::domain::error::ErrorDetail::key("error-detail-upload-cancelled").to_string()
    );
}

/// Deletion uses the APIs that send to the trash: `deletefile` for a file, `deletefolderrecursive`
/// for a folder. It is not a permanent deletion, and with OAuth it cannot be restored
/// (`trashes_restorably` is not declared).
#[tokio::test]
async fn delete_file_and_folder_use_trash_methods() {
    let (mut server, provider, client) = write_fixture().await;
    let file = server
        .mock("GET", call("deletefile", &["fileid=7"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let folder = server
        .mock("GET", call("deletefolderrecursive", &["folderid=8"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let http = http!(client);
    provider
        .delete_one(&http, Path::new("pcloud://f7"))
        .await
        .expect("delete file");
    provider
        .delete_one(&http, Path::new("pcloud://d8"))
        .await
        .expect("delete folder");
    file.assert_async().await;
    folder.assert_async().await;
    assert!(!provider.deletes_permanently());
    assert!(!provider.trashes_restorably());
}

/// Deleting an empty folder is `deletefolder` (it stops at 2006 if not empty, i.e. `PCloudError`).
/// A file id is rejected without sending a request.
#[tokio::test]
async fn remove_empty_dir_uses_deletefolder() {
    let (mut server, provider, client) = write_fixture().await;
    let ok = server
        .mock("GET", call("deletefolder", &["folderid=8"]))
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let full = server
        .mock("GET", call("deletefolder", &["folderid=9"]))
        .with_status(200)
        .with_body(r#"{"result":2006,"error":"Directory not empty."}"#)
        .expect(1)
        .create_async()
        .await;
    let recursive = server
        .mock(
            "GET",
            Matcher::Regex(r"^/deletefolderrecursive".to_string()),
        )
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let http = http!(client);
    let removed = provider
        .remove_empty_dir(&http, Path::new("pcloud://d8"))
        .await
        .expect("empty folder");
    assert!(matches!(removed, EmptyDirRemoval::Removed));

    let err = provider
        .remove_empty_dir(&http, Path::new("pcloud://d9"))
        .await
        .expect_err("2006");
    assert!(
        matches!(&err, AppError::PCloudError(m) if m.to_string().contains("2006")),
        "{err:?}"
    );
    let err = provider
        .remove_empty_dir(&http, Path::new("pcloud://f1"))
        .await
        .expect_err("file id");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    ok.assert_async().await;
    full.assert_async().await;
    recursive.assert_async().await;
}

/// Changing the modification time is a **`copyfile` onto itself** (the parent and name come from
/// `stat`). Attaching `noover` would conflict with the item itself and give 2004, so it is **not
/// attached**.
#[tokio::test]
async fn update_modified_time_uses_self_copyfile_with_mtime() {
    let (mut server, provider, client) = write_fixture().await;
    assert_eq!(
        provider.timestamp_change_support(),
        TimestampSupport::ModifiedOnly
    );
    assert!(!provider.server_side_ops_preserve_modified_time());
    let stat = server
        .mock("GET", stat_pattern(22))
        .with_status(200)
        .with_body(file_meta(22, 300, "memo.txt"))
        .expect(1)
        .create_async()
        .await;
    let copy = server
        .mock(
            "GET",
            // Exact match: a spelling that contains `noover` is rejected as something else. `ctime`
            // is the creation time of `stat` (1699174923 of `file_meta`) — without it the
            // self-copy makes the creation time "now" and a change of only the modification time
            // loses the creation time too (PR #2747 review P2).
            Matcher::Regex(
                r"^/copyfile\?fileid=22&tofolderid=300&toname=memo\.txt&mtime=981173106&ctime=1699174923$"
                    .to_string(),
            ),
        )
        .with_status(200)
        .with_body(OK)
        .expect(1)
        .create_async()
        .await;
    let noover = server
        .mock("GET", call("copyfile", &["noover=1"]))
        .with_status(200)
        .with_body(OK)
        .expect(0)
        .create_async()
        .await;

    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    provider
        .update_modified_time(&http!(client), Path::new("pcloud://f22"), when)
        .await
        .expect("update_modified_time");
    stat.assert_async().await;
    copy.assert_async().await;
    noover.assert_async().await;

    // It cannot be used for folders (`copyfile` is for files only).
    let err = provider
        .update_modified_time(&http!(client), Path::new("pcloud://d1"), when)
        .await
        .expect_err("folder");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");
}

/// `createfolder` returns the `pcloud://d<folderid>` of the new folder. The name is URL-encoded.
#[tokio::test]
async fn create_dir_returns_folder_path() {
    let (mut server, provider, client) = write_fixture().await;
    let m = server
        .mock(
            "GET",
            call(
                "createfolder",
                &["folderid=4", "name=%E8%B3%87%E6%96%99%20A"],
            ),
        )
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d77","name":"資料 A","isfolder":true,
            "folderid":77,"parentfolderid":4}}"#,
        )
        .expect(1)
        .create_async()
        .await;
    let path = provider
        .create_dir(&http!(client), Path::new("pcloud://d4"), "資料 A")
        .await
        .expect("create_dir");
    assert_eq!(path, Path::new("pcloud://d77"));
    m.assert_async().await;

    // An empty name is rejected without sending a request.
    let err = provider
        .create_dir(&http!(client), Path::new("pcloud://d4"), "")
        .await
        .expect_err("empty name");
    assert!(matches!(err, AppError::InvalidPath(_)), "{err:?}");
}

/// Writes too go through **the same region resolution as reads**: if unresolved and the first
/// candidate gives 2094, the next step is the second, and after resolution requests go only to the
/// second (`createfolder` hits both only the first time, and one of them from the second time on).
#[tokio::test]
async fn writes_go_through_region_resolution() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    let first_mock = first
        .mock("GET", Matcher::Regex(r"^/createfolder\?".to_string()))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let second_mock = second
        .mock("GET", Matcher::Regex(r"^/createfolder\?".to_string()))
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(r#"{"result":0,"metadata":{"id":"d9","name":"x","isfolder":true,"folderid":9}}"#)
        .expect(2)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    for _ in 0..2 {
        provider
            .create_dir(&http!(client), Path::new("pcloud://d0"), "x")
            .await
            .expect("create_dir");
    }
    first_mock.assert_async().await;
    second_mock.assert_async().await;
}

// ─── Resolving an existing item of the same name (self-review high) ───────────

/// `resolve_existing` lists the children and returns the **actual id**, and `name_exists` becomes
/// true.
///
/// With the default `Ok(None)` left as is, the combination with `requires_create_before_write() ==
/// true` makes the common layer assume "nothing exists" (`unique_name::name_exists`) — numbering
/// for new creation does not take effect and fails with 2004, a copy from another FS shows no
/// conflict dialog, and a hierarchical copy into an existing folder stops.
#[test]
fn resolve_existing_finds_the_same_name_by_listing() {
    let mut server = Server::new();
    let _list = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(
            r#"{"result":0,"metadata":{"id":"d0","name":"/","isfolder":true,"folderid":0,"contents":[
                {"id":"f20","name":"New File","isfolder":false,"fileid":20,"size":0},
                {"id":"d30","name":"proj","isfolder":true,"folderid":30}]}}"#,
        )
        .create();
    let fs = create_test_fs(&[server.url()]);
    let w = fs.as_writable().expect("pCloud is writable");

    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "New File")
            .expect("should be able to list"),
        Some(PathBuf::from("f20"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "proj")
            .expect("should be able to list"),
        Some(PathBuf::from("d30"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("pcloud://d0"), "new file")
            .expect("should be able to list"),
        None,
        "case is distinguished"
    );
    assert!(crate::application::unique_name::name_exists(
        &fs,
        Path::new("pcloud://d0"),
        "New File"
    ));
    assert!(!crate::application::unique_name::name_exists(
        &fs,
        Path::new("pcloud://d0"),
        "Other"
    ));
}

/// With an unresolved region, a **failure** response other than authentication must not be cached
/// (self-review low).
///
/// If the host were pinned on a failure and it turned out to be the wrong region, 2094 would
/// continue from then on and not be fixed until the next sign-in. It is pinned only on success.
#[tokio::test]
async fn region_is_cached_only_on_success() {
    let mut first = Server::new_async().await;
    let mut second = Server::new_async().await;
    // First call: candidate 1 returns 2009 (a failure) → not cached.
    // Second call: candidate 1 gives 2094 and candidate 2 succeeds → it succeeds on candidate 2
    // unless it was pinned to candidate 1.
    let stat_fail = first
        .mock("GET", Matcher::Regex(r"^/stat\?".to_string()))
        .with_status(200)
        .with_body(r#"{"result":2009,"error":"File not found."}"#)
        .expect(1)
        .create_async()
        .await;
    let list_first = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .expect(1)
        .create_async()
        .await;
    let list_second = second
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(LIST_BODY)
        .expect(1)
        .create_async()
        .await;

    let provider = provider_with_hosts(&[first.url(), second.url()]);
    let client = client();
    let err = provider
        .get_metadata(&http!(client), Path::new("pcloud://f9"))
        .await
        .expect_err("2009 is a failure");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    provider
        .list_page(&http!(client), Path::new("pcloud://d0"), None)
        .await
        .expect("should succeed on candidate 2 (not pinned to candidate 1)");

    stat_fail.assert_async().await;
    list_first.assert_async().await;
    list_second.assert_async().await;
}

/// A conflict in a move that does not change the name must not become `AlreadyExists("")` (an
/// empty name) (self-review low).
#[tokio::test]
async fn move_conflict_without_new_name_keeps_a_name() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/renamefile\?".to_string()))
        .with_status(200)
        .with_body(r#"{"result":2004,"error":"File or folder already exists."}"#)
        .create_async()
        .await;
    let provider = provider_with_hosts(&[server.url()]);
    let client = client();
    let err = provider
        .move_one(
            &http!(client),
            Path::new("pcloud://f5"),
            Path::new("pcloud://d6"),
            None,
            None,
        )
        .await
        .expect_err("2004 is a conflict");
    match err {
        AppError::AlreadyExists(name) => assert!(!name.is_empty(), "the name is empty"),
        other => panic!("should be AlreadyExists: {other:?}"),
    }
}

// ─── Timeouts of the cloud clients (#3184) ────────────────────────────────────

/// The streamed `PUT uploadfile` must wait for an answer that arrives later than the idle limit
/// of the upload client: the request carries its own deadline from the body length
/// (`upload_timeout`). It drives [`writer::open_write`] with an upload client, as
/// `PCloudProvider::open_write` builds the target (`stat` comes first there, and one endpoint
/// that answers every request slowly cannot serve it).
#[test]
fn pcloud_upload_survives_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::After {
        delay: Duration::from_secs(2),
        status: 200,
        body: r#"{"result":0,"metadata":[{"id":"f1","name":"a.txt","isfolder":false}]}"#
            .to_string(),
    });
    let (result, _) = finish_within_guard(move || {
        let target = writer::UploadTarget {
            client: crate::infrastructure::http_client::cloud_upload_client_with(
                Duration::from_secs(5),
                Duration::from_secs(1),
            ),
            token: "dummy_token".to_string(),
            base: url,
            parent_folder_id: 0,
            name: "a.txt".to_string(),
            subject: "pcloud://f1".to_string(),
            auth: None,
        };
        let mut w = writer::open_write(target, None, None).map_err(|e| e.to_string())?;
        w.write_all(b"hello").map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())
    });
    result.expect("pCloud streamed PUT: the slow reply should be waited for");
}

/// The answer to `uploadfile` is read inside the stall watch: a server that sends the headers and
/// the start of the JSON and then stops fails the upload by the idle limit, not by the overall cap
/// (which is hours for a large file).
#[test]
fn pcloud_upload_fails_when_the_answer_body_stops() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::StallBody { status: 200 });
    let (result, elapsed) = finish_within_guard(move || {
        let target = writer::UploadTarget {
            client: crate::infrastructure::http_client::cloud_upload_client_with(
                Duration::from_secs(5),
                Duration::from_secs(1),
            ),
            token: "dummy_token".to_string(),
            base: url,
            parent_folder_id: 0,
            name: "a.txt".to_string(),
            subject: "pcloud://f1".to_string(),
            auth: None,
        };
        let mut spool = tempfile::tempfile().expect("a temporary file");
        spool.write_all(b"hello").expect("write the spool");
        std::io::Seek::rewind(&mut spool).expect("rewind the spool");
        crate::infrastructure::async_utils::block_on_async(writer::upload(
            target,
            spool,
            5,
            None,
            None,
            Duration::from_secs(1),
        ))
        .expect("the runtime runs the upload")
    });
    match result {
        Err(AppError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
        other => panic!("should fail with a timeout: {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(5),
        "it should fail by the idle limit, took {elapsed:?}"
    );
}

/// Deleting a folder is worked on by the server for as long as it takes: it goes through the
/// transfer client with its own overall deadline instead of the API client's idle limit.
#[test]
fn pcloud_delete_folder_recursive_survives_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::After {
        delay: Duration::from_secs(2),
        status: 200,
        body: r#"{"result":0}"#.to_string(),
    });
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(std::slice::from_ref(&url))
            .with_http_timeouts(Duration::from_secs(5), Duration::from_secs(1));
        let provider = provider_with_hosts(std::slice::from_ref(&url));
        let token = fs.get_token().map_err(|e| e.to_string())?;
        let http = fs.http(&token);
        crate::infrastructure::async_utils::block_on_async(
            provider.delete_one(&http, Path::new("pcloud://d5")),
        )
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    });
    result.expect("pCloud deletefolderrecursive: the slow reply should be waited for");
}

/// The wiring of the upload client through `PCloudProvider::open_write`: `stat` answers at once
/// (the API client, idle limit 1 s), and `uploadfile` answers after 2 s, which only the upload
/// client survives.
#[test]
fn pcloud_open_write_through_the_provider_survives_a_slow_upload_reply() {
    use crate::infrastructure::http_client::test_servers::{Reply, Route};
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    let (_rt, url) = serve_blocking(Reply::Routes(vec![
        Route {
            prefix: "/stat",
            delay: Duration::ZERO,
            status: 200,
            body: file_meta(22, 300, "memo.txt"),
        },
        Route {
            prefix: "/uploadfile",
            delay: Duration::from_secs(2),
            status: 200,
            body: upload_body(22, 300, "memo.txt"),
        },
    ]));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&[url])
            .with_http_timeouts(Duration::from_secs(5), Duration::from_secs(1));
        let mut writer = fs
            .open_write(Path::new("pcloud://f22"), Some(5), None, None)
            .map_err(|e| e.to_string())?;
        writer.write_all(b"hello").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("pCloud open_write: the slow upload reply should be waited for");
}

// ─── A refused token drops the session (#3187) ────────────────────────────────

/// An auth service for `dummy_token` that counts the session-lost announcements.
fn counting_auth() -> (
    Arc<crate::application::auth_service::AuthService>,
    Arc<AtomicU64>,
) {
    let auth = auth_service_with_token("dummy_token", ServiceType::PCloud);
    let losses = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&losses);
    auth.set_session_lost_listener(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    (auth, losses)
}

/// pCloud tokens have no refresh token, so a 2094 on every host means the token is dead: the
/// session is dropped and announced once, however many operations hit the refusal.
#[test]
fn listing_refused_with_2094_drops_the_session_and_announces_once() {
    let mut server = Server::new();
    let _mock = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .create();
    let (auth, losses) = counting_auth();
    let mut fs = PCloudFileSystem::new(Arc::clone(&auth));
    fs.provider_mut().hosts = vec![server.url()];

    assert!(collect_directory(&fs, Path::new("pcloud://d0")).is_err());
    assert!(
        !auth.is_authenticated().unwrap(),
        "dropped after the refusal"
    );
    assert!(collect_directory(&fs, Path::new("pcloud://d0")).is_err());
    assert_eq!(losses.load(Ordering::SeqCst), 1, "announced exactly once");
}

/// **A token whose app access was revoked is answered `2095`, not `2094`** (measured on the real
/// service, #3187): it is a refusal too, so the session is dropped. Mapped to a plain
/// `PCloudError` before, the operation failed with the raw message and the service stayed
/// connected.
#[test]
fn listing_refused_with_2095_revoked_drops_the_session() {
    let mut server = Server::new();
    let _mock = server
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(
            r#"{"result":2095,"error":"Revoked 'access_token' provided, you need to re-authorize the application."}"#,
        )
        .create();
    let (auth, losses) = counting_auth();
    let mut fs = PCloudFileSystem::new(Arc::clone(&auth));
    fs.provider_mut().hosts = vec![server.url()];

    assert!(matches!(
        collect_directory(&fs, Path::new("pcloud://d0")),
        Err(AppError::Unauthorized)
    ));
    assert!(!auth.is_authenticated().unwrap());
    assert_eq!(losses.load(Ordering::SeqCst), 1);
}

/// **A revoked token is a refusal at the first host that says so** (#3187 review). Treated as a
/// possible wrong region, the next host was tried, and its network error (a timeout, a 503)
/// replaced the refusal: the dead session and its stored token stayed.
#[test]
fn revoked_token_is_refused_without_trying_the_other_region() {
    let mut first = Server::new();
    let mut second = Server::new();
    let _revoked = first
        .mock("GET", listfolder_pattern(0))
        .with_status(200)
        .with_body(r#"{"result":2095,"error":"Revoked 'access_token' provided"}"#)
        .create();
    let other_region = second
        .mock("GET", listfolder_pattern(0))
        .with_status(503)
        .expect(0)
        .create();
    let (auth, losses) = counting_auth();
    let mut fs = PCloudFileSystem::new(Arc::clone(&auth));
    fs.provider_mut().hosts = vec![first.url(), second.url()];

    assert!(matches!(
        collect_directory(&fs, Path::new("pcloud://d0")),
        Err(AppError::Unauthorized)
    ));
    other_region.assert();
    assert!(!auth.is_authenticated().unwrap());
    assert_eq!(losses.load(Ordering::SeqCst), 1);
}

/// The upload does not go through `api_request`, so it reports a refusal itself.
#[test]
fn upload_refused_with_2094_drops_the_session() {
    let mut server = Server::new();
    let _mock = server
        .mock("PUT", Matcher::Regex(r"^/uploadfile".to_string()))
        .with_status(200)
        .with_body(INVALID_TOKEN)
        .create();
    let (auth, losses) = counting_auth();
    let target = writer::UploadTarget {
        client: client(),
        token: "dummy_token".to_string(),
        base: server.url(),
        parent_folder_id: 0,
        name: "a.txt".to_string(),
        subject: "pcloud://f1".to_string(),
        auth: Some(Arc::clone(&auth)),
    };
    let mut w = writer::open_write(target, None, None).expect("open_write");
    w.write_all(b"hello").expect("write");
    assert!(w.flush().is_err(), "the refused upload fails");
    assert!(
        !auth.is_authenticated().unwrap(),
        "dropped after the refusal"
    );
    assert_eq!(losses.load(Ordering::SeqCst), 1);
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
            let is_folder = |kind: &str| kind == "folder";
            let id = |kind: &str, number: u64| {
                let prefix = if is_folder(kind) { "d" } else { "f" };
                format!("{prefix}{number}")
            };
            let entry = |kind: &str, number: u64| {
                format!(
                    r#"{{"id":"{}","name":"x","isfolder":{},"{kind}id":{number}}}"#,
                    id(kind, number),
                    is_folder(kind),
                )
            };
            let _listing = server
                .mock("GET", listfolder_pattern(0))
                .with_status(200)
                .with_body(format!(
                    r#"{{"result":0,"metadata":{{"id":"d0","name":"/","isfolder":true,"folderid":0,
                    "contents":[{}]}}}}"#,
                    entry(existing, 9),
                ))
                .create();
            let _source = server
                .mock(
                    "GET",
                    if is_folder(source) {
                        listfolder_nofiles_pattern(10)
                    } else {
                        stat_pattern(10)
                    },
                )
                .with_status(200)
                .with_body(format!(
                    r#"{{"result":0,"metadata":{}}}"#,
                    entry(source, 10)
                ))
                .create();
            let _next = server
                .mock("GET", stat_pattern(11))
                .with_status(200)
                .with_body(
                    r#"{"result":0,"metadata":{"id":"f11","name":"ok.txt","isfolder":false,"fileid":11}}"#,
                )
                .create();
            let method = if is_move { "renamefile" } else { "copyfile" };
            let carried = server
                .mock(
                    "GET",
                    call(method, &["fileid=11", "tofolderid=0", "noover=1"]),
                )
                .with_status(200)
                .with_body(OK)
                .expect(1)
                .create();

            let fs = create_test_fs(&[server.url()]);
            let noop = crate::domain::job_ui::NoopJobUiDelegate;
            let mut conflict = crate::domain::job_ui::ConflictResolver::with_unattended(
                &noop,
                true,
                crate::domain::job_ui::UnattendedPolicy::Overwrite,
            );
            let srcs = [
                PathBuf::from(format!("pcloud://{}", id(source, 10))),
                PathBuf::from("pcloud://f11"),
            ];
            let names = vec!["x".to_string(), "ok.txt".to_string()];
            let dest = Path::new("pcloud://d0");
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

/// The link of `getfilelink` is signed and needs no sign-in, so it must not reach the message of a
/// failed download (#3486).
#[test]
fn a_failed_download_does_not_put_the_signed_link_in_the_error() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::serve_blocking;

    let (_rt, host) = serve_blocking(Reply::Raw(Vec::new()));
    let mut server = Server::new();
    let _link = server
        .mock("GET", Matcher::Regex(r"^/getfilelink".to_string()))
        .with_status(200)
        .with_body(format!(
            r#"{{"result":0,"hosts":["{host}"],"path":"/not-a-real-signature/a.txt"}}"#
        ))
        .create();

    let fs = create_test_fs(&[server.url()]);
    let Err(error) = fs.open_read(Path::new("pcloud://f22")) else {
        panic!("a dropped connection should fail the download");
    };
    let text = error.to_string();
    assert!(!text.contains("not-a-real-signature"), "{text}");
    assert!(!text.contains(&host), "{text}");
    assert!(text.contains("connection closed"), "{text}");
}

/// serde quotes the value it rejects, which in this answer can be the link itself (#3486).
#[test]
fn an_unexpected_link_answer_does_not_put_its_value_in_the_error() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", Matcher::Regex(r"^/getfilelink".to_string()))
        .with_status(200)
        .with_body(r#"{"result":0,"hosts":"https://example.invalid/not-a-real-signature"}"#)
        .create();

    let fs = create_test_fs(&[server.url()]);
    let Err(error) = fs.open_read(Path::new("pcloud://f22")) else {
        panic!("an answer of another shape should fail the download");
    };
    let text = error.to_string();
    assert!(!text.contains("example.invalid"), "{text}");
    assert!(text.contains("unexpected data"), "{text}");
}
