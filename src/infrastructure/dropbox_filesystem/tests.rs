//! Tests of the Dropbox file system (`RestCloudFileSystem<DropboxProvider>`).
//!
//! - Pure functions (the path conversion, JSON parsing and `FileItem` conversion of `models.rs`)
//!   need no server.
//! - The api/reader/writer layers stand up a mock server with `mockito` and verify by pointing
//!   both the api and content hosts at it with `with_base_url` /
//!   `provider_mut().content_base_url`. (The api's `/files/list_folder` and the like do not
//!   collide in path with the content's `/files/upload` and the like, so a single mock server URL
//!   can serve both.)

use super::models::{DropboxEntry, ListFolderResponse, path_display_to_url, url_to_api_path};
use super::{DropboxFileSystem, DropboxProvider, header_safe_json};
use crate::domain::auth::ServiceType;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    FileSystem, FileType, SearchableFileSystem, TrashedItem, VecSink, WebOpenableFileSystem,
    WritableFileSystem, collect_directory,
};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate, OverwriteChoice};
use crate::domain::virtual_path::SearchQuery;
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

// ─── Test scaffolding ─────────────────────────────────────────────────

/// Creates a Dropbox FS with both api and content pointed at `url` (the mock server).
fn create_test_fs(url: &str) -> DropboxFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::Dropbox);
    let mut fs = DropboxFileSystem::new(auth_service).with_base_url(url);
    // Point the content API (upload/download) at the same mock server too.
    fs.provider_mut().content_base_url = url.to_string();
    fs
}

/// Builds a path in the Dropbox Web URL form (`https://www.dropbox.com/home/...`).
fn home_url(rel: &str) -> PathBuf {
    if rel.is_empty() {
        PathBuf::from("https://www.dropbox.com/home")
    } else {
        PathBuf::from(format!("https://www.dropbox.com/home/{}", rel))
    }
}

// ─── header_safe_json (ASCII escape for Dropbox-API-Arg) ───────────────────

#[test]
fn header_safe_json_keeps_ascii_unchanged() {
    let v = serde_json::json!({ "path": "/Work/Reports/Q1.txt", "mode": "add" });
    let s = header_safe_json(&v);
    assert!(s.is_ascii());
    // It is ASCII only, so it matches the output of serde_json
    assert_eq!(s, v.to_string());
}

#[test]
fn header_safe_json_escapes_non_ascii() {
    let v = serde_json::json!({ "path": "/日本語.txt" });
    let s = header_safe_json(&v);
    // Everything is converted to ASCII and can be put into reqwest's HeaderValue
    assert!(s.is_ascii(), "output must be ASCII-only, got: {}", s);
    // `日` = U+65E5 is escaped to `\u65e5`
    assert!(s.contains("\\u65e5"), "got: {}", s);
    assert!(!s.contains('日'));
    // The structure and the ASCII part of the path are preserved
    assert!(s.contains("\"path\""));
    assert!(s.contains(".txt"));
}

#[test]
fn header_safe_json_escapes_non_bmp_as_surrogate_pair() {
    // The emoji 😀 = U+1F600 becomes the surrogate pair 😀
    let v = serde_json::json!({ "path": "/😀.txt" });
    let s = header_safe_json(&v);
    assert!(s.is_ascii());
    assert!(s.contains("\\ud83d\\ude00"), "got: {}", s);
}

// ─── Path conversion (models.rs, no server needed) ─────────────────────────────────────

#[test]
fn url_to_api_path_strips_home_prefix() {
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/Work/Projects").unwrap(),
        "/Work/Projects"
    );
}

#[test]
fn url_to_api_path_root_is_empty() {
    // The root (home itself) is the empty string = the Dropbox API's way of specifying the root.
    assert_eq!(url_to_api_path("https://www.dropbox.com/home").unwrap(), "");
}

/// A URL from which `/home` cannot be stripped is made an error **instead of being folded into
/// the empty string (= the root specification)** (#1800).
///
/// While it was folded, pasting a sharing link made `files/list_folder` enumerate **the account
/// root** with neither an error nor a warning, and in-app it was indistinguishable from having
/// opened the root.
///
/// In #1806 the entry point came to accept a sharing link too as `VirtualPath::Dropbox`, but that
/// is a form in which the entry point of the enumeration (`resolve_sharing_url`) hands it here
/// **after replacing it with a canonical path**, so the contract of this function does not change
/// — if a sharing link is passed as is, it is an error. This is closed off here as a type so that
/// **the same swallowing is never created again**.
#[test]
fn url_to_api_path_rejects_urls_outside_home() {
    for url in [
        // Sharing links (the current form, folder sharing, the old form).
        "https://www.dropbox.com/scl/fi/abc123/report.xlsx",
        "https://www.dropbox.com/scl/fo/def456/AAA",
        "https://www.dropbox.com/s/xyz789/notes.txt",
        // Any page on dropbox.com.
        "https://www.dropbox.com/login",
        "https://www.dropbox.com/",
        "https://www.dropbox.com",
        // **Next to** `/home`. Without looking at the boundary it would become an API path
        // `work/x` with no leading slash.
        "https://www.dropbox.com/homework/x",
        // Not even Dropbox in the first place.
        "https://example.com/home/Work",
    ] {
        assert!(
            matches!(url_to_api_path(url), Err(AppError::UnsupportedUrl(u)) if u == url),
            "a URL not under `/home` must be an error, not folded into the root specification: {url}"
        );
    }
}

#[test]
fn url_to_api_path_normalizes_backslashes() {
    // Normalizes the "\\" that Windows' PathBuf::join may insert to "/".
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home\\Work\\a.txt").unwrap(),
        "/Work/a.txt"
    );
}

/// A root with a trailing slash (`…/home/`) is collapsed to `…/home` by the entry point, so it
/// does not reach here.
///
/// Even if it did, the API path would be `/`, and Dropbox accepts the root **only as the empty
/// string**, so it fails with `path/malformed_path`. The boundary that there is a single place
/// that collapses it (`from_string`) is written down here.
#[test]
fn url_to_api_path_does_not_canonicalize_the_trailing_slash_root() {
    use crate::domain::virtual_path::VirtualPath;

    assert_eq!(
        VirtualPath::from_string("https://www.dropbox.com/home/").to_canonical_url(),
        "https://www.dropbox.com/home",
        "the spelling of the root is collapsed to one at the entry point"
    );
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/").unwrap(),
        "/"
    );
}

#[test]
fn url_to_api_path_decodes_percent_encoding() {
    // Restores the segments that path_display_to_url encoded.
    assert_eq!(
        url_to_api_path("https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt").unwrap(),
        "/日本語.txt"
    );
}

/// Even if a URL with a query is pasted, the path that reaches the FS boundary already has the
/// query removed (#1788).
///
/// The query is dropped at a single point, `VirtualPath::from_string`, and this confirms from the
/// FS side that the invariant actually holds. Before it was dropped, `/Work?role=personal` was
/// sent to the API, and the URL handed to the browser was also broken into a form with two `?`
/// (`…/home?preview=Work?role=personal`).
#[test]
fn query_bearing_url_reaches_the_filesystem_without_its_query() {
    use crate::domain::virtual_path::VirtualPath;

    let stored = VirtualPath::from_string("https://www.dropbox.com/home/Work?role=personal")
        .to_canonical_url();
    assert_eq!(url_to_api_path(&stored).unwrap(), "/Work");

    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs.browser_url(&PathBuf::from(stored)).unwrap();
    assert_eq!(url, "https://www.dropbox.com/home?preview=Work");
    assert_eq!(
        url.matches('?').count(),
        1,
        "only one raw `?` allowed: {url}"
    );
}

#[test]
fn path_display_to_url_encodes_segments() {
    assert_eq!(
        path_display_to_url("/Work/Reports/Q1.txt"),
        "https://www.dropbox.com/home/Work/Reports/Q1.txt"
    );
    // A non-ASCII segment is URL-encoded
    assert_eq!(
        path_display_to_url("/日本語.txt"),
        "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"
    );
}

#[test]
fn path_display_to_url_root_returns_home() {
    // Empty / the root goes back to the home URL.
    assert_eq!(path_display_to_url("/"), "https://www.dropbox.com/home");
}

#[test]
fn url_api_path_round_trips() {
    let original = "/Work/日本語/Q1 Report.txt";
    let url = path_display_to_url(original);
    assert_eq!(url_to_api_path(&url).unwrap(), original);
}

// ─── item_name (the actual name = the progress dialog display name and the conflict-detection key, #765 / #1153) ──

#[test]
fn item_name_prefers_supplied_names() {
    // Prefers the human-readable name (`FileItem.name`, #467) carried along by the presentation
    // layer.
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    let names = vec!["My File.txt".to_string()];
    assert_eq!(p.item_name(&path, Some(&names), 0), "My File.txt");
}

#[test]
fn item_name_decodes_url_encoded_fallback() {
    // Route without names: `file_name()` returns the URL-encoded form ("My%20File.txt"), so decode
    // it back to the actual name ("My File.txt") (#765).
    let p = DropboxProvider::create();
    let path = home_url("Work/My%20File.txt");
    assert_eq!(p.item_name(&path, None, 0), "My File.txt");
}

#[test]
fn item_name_decodes_non_ascii_fallback() {
    // A non-ASCII segment is also encoded by `path_display_to_url`, so decode it.
    let p = DropboxProvider::create();
    let path = home_url("%E6%97%A5%E6%9C%AC%E8%AA%9E.txt");
    assert_eq!(p.item_name(&path, None, 0), "日本語.txt");
}

// ─── DropboxEntry → FileItem / JSON parsing (models.rs) ───────────────────────

#[test]
fn dropbox_entry_maps_file_fields() {
    let entry: DropboxEntry = serde_json::from_str(
        r#"{".tag":"file","name":"memo.txt","path_display":"/Work/memo.txt","size":42,"server_modified":"2024-01-02T03:04:05Z"}"#,
    )
    .expect("file entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
    assert_eq!(item.size, 42);
    assert_eq!(
        item.path,
        PathBuf::from("https://www.dropbox.com/home/Work/memo.txt")
    );
    assert!(item.last_modified.is_some(), "server_modified should parse");
}

#[test]
fn dropbox_entry_maps_folder_type() {
    let entry: DropboxEntry =
        serde_json::from_str(r#"{".tag":"folder","name":"docs","path_display":"/docs"}"#)
            .expect("folder entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.file_type, FileType::Directory);
    // When size is omitted it is default(0)
    assert_eq!(item.size, 0);
    assert!(item.last_modified.is_none());
}

#[test]
fn dropbox_entry_without_path_display_falls_back_to_home() {
    let entry: DropboxEntry =
        serde_json::from_str(r#"{".tag":"file","name":"x.txt"}"#).expect("entry should parse");
    let item = entry.to_file_item();
    assert_eq!(item.path, PathBuf::from("https://www.dropbox.com/home"));
}

#[test]
fn list_folder_response_parses_pagination_fields() {
    let resp: ListFolderResponse = serde_json::from_str(
        r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"CUR","has_more":true}"#,
    )
    .expect("list_folder response should parse");
    assert_eq!(resp.entries.len(), 1);
    assert_eq!(resp.cursor, "CUR");
    assert!(resp.has_more);
}

// ─── Resolving sharing links (#1806, mockito) ─────────────────────────────────────

/// A folder's sharing link (the current form). `rlkey` is part of the link, so it is included in
/// the spelling.
const FOLDER_SHARING_URL: &str = "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k1&dl=0";
/// A file's sharing link (the old form).
const FILE_SHARING_URL: &str = "https://www.dropbox.com/s/xyz789/report.xlsx?dl=0";

/// A folder's sharing link **is swapped for an enumeration of the canonical path** (#1806).
///
/// Once swapped, it goes through exactly the same route as an ordinary item from then on — the
/// paths of children, `join` / `parent` and download all hold without a second path space
/// dedicated to sharing links.
///
/// **The case on the `path_display` side is the correct one.** Using the `path_lower` returned by
/// the first round trip as is as the item URL gives `…/home/work/aaa`, a **different value** from
/// the `…/home/Work/AAA` that ordinary navigation produces. Tab merging (#1712), history
/// de-duplication and the match against the current path all look at value equality, so they all
/// miss. The second round trip (`files/get_metadata`) is paid for that reason.
#[test]
fn sharing_link_listing_resolves_to_the_canonical_path() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "url": FOLDER_SHARING_URL }),
        ))
        .with_status(200)
        // `path_lower` is lowercased (Dropbox's specification).
        .with_body(r#"{".tag":"folder","id":"id:abc","name":"AAA","path_lower":"/work/aaa"}"#)
        .expect(1)
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "id:abc" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"AAA","path_display":"/Work/AAA"}"#)
        .expect(1)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        // The enumeration goes to the **API path after resolution**. If sent as the sharing link,
        // `url_to_api_path` cannot strip it and it becomes an error (#1800 stopped folding it into
        // the root specification).
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/Work/AAA" }),
        ))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"a.txt","path_display":"/Work/AAA/a.txt","size":3}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    // Before resolution the cache is empty, so there is no material to substitute
    // (`SharingUrlResolver` is a no-op).
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        None
    );

    let items = collect_directory(&fs, Path::new(FOLDER_SHARING_URL)).expect("list should succeed");
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].path,
        PathBuf::from("https://www.dropbox.com/home/Work/AAA/a.txt"),
        "children must be in the canonical path space"
    );

    // `SharingUrlResolver` reads the cache that the enumeration filled, and the tab's path changes
    // to the canonical URL.
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home/Work/AAA")),
        "must be the spelling of `path_display`, not the lowercase of `path_lower`"
    );
}

/// A file's sharing link resolves to the **parent folder** (#1806).
///
/// Even if the path of the file itself were returned, `files/list_folder` would just fail with
/// `not_folder` and the user could see nothing — that is no different from the state of #1800,
/// which stopped at "this URL cannot be opened". If the parent folder is opened, the target file
/// is in its listing, and the address bar and breadcrumbs also show the resolved destination, so
/// where it opened is not hidden.
#[test]
fn sharing_link_to_a_file_resolves_to_its_parent_folder() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        .with_body(
            r#"{".tag":"file","id":"id:f1","name":"report.xlsx","path_lower":"/work/report.xlsx"}"#,
        )
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"report.xlsx","path_display":"/Work/report.xlsx"}"#)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/Work" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"report.xlsx","path_display":"/Work/report.xlsx","size":9}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, Path::new(FILE_SHARING_URL)).expect("list should succeed");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "report.xlsx");
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FILE_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home/Work"))
    );
}

/// A sharing link to a file directly under the root falls to the root (#1806).
///
/// Taking the parent with a bare `rsplit('/')` gives the empty string, and
/// `path_display_to_url("")` returns `…/home` — the Dropbox API's root specification is the empty
/// string, so the enumeration holds only when everything lines up that far.
#[test]
fn sharing_link_to_a_file_at_the_root_resolves_to_the_root() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","id":"id:f2","name":"a.txt","path_lower":"/a.txt"}"#)
        .create();
    let _get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt"}"#)
        .create();
    let _list = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "" })))
        .with_status(200)
        .with_body(r#"{"entries":[],"cursor":"","has_more":false}"#)
        .create();

    let fs = create_test_fs(&server.url());
    collect_directory(&fs, Path::new(FILE_SHARING_URL)).expect("list should succeed");
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FILE_SHARING_URL)),
        Some(PathBuf::from("https://www.dropbox.com/home"))
    );
}

/// A sharing link made by someone else is stopped with **an error that says so** (#1806).
///
/// `path_lower` is returned only when "the link target is in one's own Dropbox and the creator of
/// the link is also oneself". If it is missing, it has no place in one's own path space, so there
/// is no destination to translate to in the first place. It is separated from
/// [`AppError::UnsupportedUrl`] ("this URL cannot be opened") because **the spelling of the URL is
/// correct** — retyping would not fix it, so what should be told differs.
///
/// **The second round trip does not happen.** Even with an `id`, `files/get_metadata` can look up
/// only one's own items, and sending it would just return a 409 and waste a round trip.
#[test]
fn sharing_link_outside_the_account_is_reported_as_such() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/sharing/get_shared_link_metadata")
        .with_status(200)
        // Even for someone else's link, `id` and `name` are returned. The only material for the
        // branch is whether `path_lower` is present.
        .with_body(r#"{".tag":"folder","id":"id:zzz","name":"Shared"}"#)
        .expect(1)
        .create();
    let no_get = server
        .mock("POST", "/files/get_metadata")
        .with_status(200)
        .with_body(r#"{".tag":"folder","name":"Shared","path_display":"/Shared"}"#)
        .expect(0)
        .create();
    let no_list = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(r#"{"entries":[],"cursor":"","has_more":false}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let err = collect_directory(&fs, Path::new(FOLDER_SHARING_URL)).expect_err("should fail");
    assert!(
        matches!(&err, AppError::SharingLinkNotInAccount(u) if u == FOLDER_SHARING_URL),
        "must say \"not in your own account\" together with the URL of the sharing link: {err:?}"
    );
    no_get.assert();
    no_list.assert();
    // Since it failed, the cache is not filled. The value stays as the sharing link, but
    // `parent()` / `join()` treat it as an opaque locator, so nothing breaks (#1796 / #1808).
    assert_eq!(
        fs.resolve_canonical_path(Path::new(FOLDER_SHARING_URL)),
        None
    );
}

/// **Server search is not taken on for a sharing-link base** (#1806).
///
/// The `options.path` of `search_v2` requires an API path that went through `url_to_api_path`,
/// but a sharing link cannot be stripped that way. If it is yielded to the scan, resolution takes
/// effect on the enumeration side the scan calls, and what is under the canonical path is searched
/// normally (the same arrangement as the Graph twin's
/// `search_capability_declines_sharing_link_bases`).
///
/// **A control is needed** — a mutation that makes it "always false" would pass if only sharing
/// links were looked at.
#[test]
fn search_capability_declines_sharing_link_bases() {
    // No round trip happens (the capability declaration is a pure determination). The base URL is
    // not used.
    let fs = create_test_fs("http://127.0.0.1:1");
    let query = SearchQuery::new("report");
    for url in [FOLDER_SHARING_URL, FILE_SHARING_URL] {
        assert!(
            !fs.supports_search(Path::new(url), &query),
            "a sharing-link base is not taken on: {url}"
        );
    }
    assert!(
        fs.supports_search(&home_url("Work"), &query),
        "an ordinary location is taken on as before"
    );
}

// ─── Listing (list_folder / continue, mockito) ─────────────────────────────────

#[test]
fn list_directory_maps_entries_and_sorts_folders_first() {
    let mut server = Server::new();
    // Even if files are returned first and folders after, finalize_listing puts folders first.
    let _m = server
        .mock("POST", "/files/list_folder")
        // The contract for enumerating the root is to send the API path "" plus non-recursive.
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "", "recursive": false }),
        ))
        .with_status(200)
        .with_body(
            r#"{"entries":[
                {".tag":"file","name":"memo.txt","path_display":"/memo.txt","size":42},
                {".tag":"folder","name":"docs","path_display":"/docs"}
            ],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, &home_url("")).expect("list should succeed");

    assert_eq!(items.len(), 2);
    // Folders first
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].size, 42);
}

#[test]
fn list_directory_paginates_with_continue_cursor() {
    let mut server = Server::new();
    // Page 1: returns a cursor with has_more=true.
    let _p0 = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"CUR","has_more":true}"#,
        )
        .create();
    // Page 2: the contract is that continue forwards the cursor "CUR" of page 1.
    let _p1 = server
        .mock("POST", "/files/list_folder/continue")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "CUR" })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"b.txt","path_display":"/b.txt"}],"cursor":"","has_more":false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, &home_url("")).expect("pagination should collect all pages");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a.txt");
    assert_eq!(items[1].name, "b.txt");
}

/// A cancellation while the first page is on its way ends the listing there: the second page is
/// not requested, and nothing is handed on (#3474).
#[test]
fn list_directory_cancelled_during_the_first_page_requests_no_second() {
    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let first = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            br#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"CUR","has_more":true}"#
                .to_vec()
        })
        .expect(1)
        .create();
    let second = server
        .mock("POST", "/files/list_folder/continue")
        .with_status(200)
        .with_body(r#"{"entries":[],"cursor":"","has_more":false}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    let result = fs.list_directory(&home_url(""), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
    first.assert();
    second.assert();
}

/// A request that fails after the user has canceled (a server that stopped answering, for example)
/// is a cancellation, not an error to show (#3474).
#[test]
fn list_directory_failing_after_a_cancellation_is_cancelled() {
    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let _failing = server
        .mock("POST", "/files/list_folder")
        .with_status(500)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            Vec::new()
        })
        .create();

    let fs = create_test_fs(&server.url());
    let result = fs.list_directory(&home_url(""), &mut VecSink::default(), Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
}

/// A cancellation while the only page is on its way: what it brought is not handed on (#3474).
#[test]
fn list_directory_cancelled_during_the_last_page_hands_nothing_on() {
    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let _page = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            br#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/a.txt"}],"cursor":"","has_more":false}"#.to_vec()
        })
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    let result = fs.list_directory(&home_url(""), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
}

/// A listing canceled before it starts does not refresh the access token (#3474).
#[test]
fn list_directory_cancelled_beforehand_does_not_refresh_the_token() {
    let (auth, refreshes) =
        crate::tests::mocks::cloud_auth_mock::auth_service_counting_refreshes(ServiceType::Dropbox);
    let fs = DropboxFileSystem::new(auth).with_base_url("http://localhost:1");
    let list = |cancel: bool| {
        fs.list_directory(
            &home_url(""),
            &mut VecSink::default(),
            Some(&AtomicBool::new(cancel)),
        )
    };

    let result = list(true);
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 0);
    // The token is due: the same listing refreshes it when it is not canceled.
    assert!(list(false).is_err(), "nothing listens there");
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
}

// ─── exists / get_item / error mapping (get_metadata, mockito) ────────────

#[test]
fn get_item_returns_file_item() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/Work/memo.txt" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"memo.txt","path_display":"/Work/memo.txt","size":7}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_item(&home_url("Work/memo.txt"))
        .expect("get_item should succeed");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
    assert_eq!(item.size, 7);
}

#[test]
fn get_item_maps_409_to_path_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .get_item(&home_url("missing.txt"))
        .expect_err("409 should map to PathNotFound");
    assert!(
        matches!(err, AppError::PathNotFound(_)),
        "expected PathNotFound, got {err:?}"
    );
}

#[test]
fn get_item_maps_401_to_unauthorized() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(401)
        .with_body(r#"{"error_summary":"expired_access_token/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .get_item(&home_url("a.txt"))
        .expect_err("401 should map to Unauthorized");
    assert!(
        matches!(err, AppError::Unauthorized),
        "expected Unauthorized, got {err:?}"
    );
}

#[test]
fn exists_true_on_metadata_hit() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(fs.exists(&home_url("a.txt")));
}

#[test]
fn exists_false_on_409() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(!fs.exists(&home_url("missing.txt")));
}

#[test]
fn try_exists_is_false_on_409_not_found() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/missing.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/.."}"#)
        .create();

    let fs = create_test_fs(&server.url());
    assert!(!fs.try_exists(&home_url("missing.txt")).unwrap());
}

/// Even a 409 other than `path/not_found` (an existing file with a viewing restriction, etc.) is
/// not "does not exist" (#2139). If folded by the status alone it becomes `Ok(false)`, and tag
/// cleanup permanently deletes that key.
#[test]
fn try_exists_keeps_a_409_that_is_not_path_not_found_as_an_error() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/locked.txt" })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/restricted_content/..","error":{".tag":"path","path":{".tag":"restricted_content"}}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let result = fs.try_exists(&home_url("locked.txt"));
    assert!(
        matches!(&result, Err(AppError::DropboxError(msg)) if msg.to_string().contains("restricted_content")),
        "{result:?}"
    );
}

#[test]
fn try_exists_propagates_a_500_and_exists_folds_it() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(500)
        .with_body("internal server error")
        .create();

    let fs = create_test_fs(&server.url());
    let result = fs.try_exists(&home_url("a.txt"));
    assert!(
        matches!(result, Err(AppError::DropboxError(_))),
        "{result:?}"
    );
    assert!(!fs.exists(&home_url("a.txt")));
}

// ─── Write-type meta operations (create_dir/create_file/rename/delete/copy/move) ─────

#[test]
fn create_dir_joins_the_parent_and_the_name() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/create_folder_v2")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/NewFolder", "autorename": false }),
        ))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"folder","name":"NewFolder","path_display":"/NewFolder"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let created = fs
        .create_dir(&home_url(""), "NewFolder", None)
        .expect("create_dir should succeed");
    // It is hierarchical path-based, so the created path is the parent and the name joined
    // (#1855).
    assert_eq!(created, home_url("NewFolder"));
}

#[test]
fn create_file_returns_path_from_response() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        // Creating an empty file builds "/Work/a.txt" from the parent "/Work" plus base_name, and
        // sends it with mode=add.
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/Work/a\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"add""#.to_string()),
            ]),
        )
        // #1080: state `Content-Length: 0` explicitly even for a zero-length body. reqwest attaches
        // neither a length header nor chunked to a zero-length body, and a server that requires a
        // length rejects it with 411 (the IIS in front of Graph actually did so, i.e. #1077). If
        // the header is missing, this mock does not match and create_file gets an Err = a
        // regression can be detected.
        .match_header("content-length", "0")
        .with_status(200)
        // The response of a real POST /2/files/upload (a bare FileMetadata) has no ".tag".
        // #764 regression: create_file must succeed in deserializing even when ".tag" is absent.
        .with_body(r#"{"name":"a.txt","path_display":"/Work/a.txt","size":0}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let created = fs
        .create_file(&home_url("Work"), "a.txt", None)
        .expect("create_file should succeed");
    assert_eq!(created, home_url("Work/a.txt"));
}

#[test]
fn rename_calls_move_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/move_v2")
        // Detects a mix-up of from_path/to_path (the contract is to replace only the name under
        // the same parent).
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Work/old.txt",
            "to_path": "/Work/new.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"new.txt","path_display":"/Work/new.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    fs.rename(&home_url("Work/old.txt"), "new.txt", None)
        .expect("rename should succeed");
    m.assert();
}

#[test]
fn delete_items_calls_delete_v2() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/a.txt" })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete should succeed");
    // The cloud cannot capture a trash path, so an empty Vec (not subject to Undo).
    assert!(trashed.is_empty());
    m.assert();
}

#[test]
fn copy_items_calls_copy_v2() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/a.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        // The contract is that src stays as is, and the destination is the original file name
        // under dest_parent.
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let dests = fs
        .copy_items(
            &[home_url("Src/a.txt")],
            None,
            None,
            &home_url("Dest"),
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy should succeed");
    assert!(dests.is_empty());
    m.assert();
    probe.assert();
}

/// The destination name of a bulk copy / bulk move (#1479) is **carried with the same spelling in
/// both the conflict detection and `to_path`**.
///
/// If the lookup target is left as the source's name, it asks about the existence of an item
/// different from the name to be placed, and overlooks a same-named item already at the
/// destination. Conversely, if it is forgotten in `to_path`, the check is done with the folded
/// name while the item is actually placed with the source's name, so same-named files from
/// different folders collide at a single destination — exactly what this feature is supposed to
/// prevent. **That the two spellings line up** is the subject here.
#[test]
fn copy_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/2024_a.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/2024_a.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"2024_a.txt","path_display":"/Dest/2024_a.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    m.assert();
    probe.assert();
}

/// Move is the same (#1479). **Fixing only copy and forgetting move** is the most common way for
/// paired verbs to drop.
#[test]
fn move_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/2024_a.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/2024_a.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"2024_a.txt","path_display":"/Dest/2024_a.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/a.txt")],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");

    m.assert();
    probe.assert();
}

#[test]
fn move_items_calls_move_v2() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/a.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let dests = fs
        .move_items(
            &[home_url("Src/a.txt")],
            None,
            None,
            &home_url("Dest"),
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("move should succeed");
    assert!(dests.is_empty());
    m.assert();
    probe.assert();
}

// ─── Conflict resolution for copy/move within the same account (#1153) ──────────────────────────
//
// `supports_native_transfer()` defaults to `true`, so this route does not go through the common
// layer's `cross_fs_copy_items` (= the place that asks about conflicts). Everything from detecting
// a same-named item at the destination to applying the conclusion of the `ConflictResolver` is
// the FS's responsibility.

/// One round trip of conflict detection that represents "no same-named item at the destination"
/// (`get_metadata` gives 409 = path/not_found).
fn no_conflict_probe(server: &mut Server, api_path: &str) -> mockito::Mock {
    server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": api_path })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..."}"#)
        .expect(1)
        .create()
}

/// The enumeration of the destination folder (used to decide whether a unique name or a
/// temporary name is free).
fn dest_listing(server: &mut Server, names: &[&str]) -> mockito::Mock {
    let entries = names
        .iter()
        .map(|n| {
            format!(
                r#"{{".tag":"file","name":"{}","path_display":"/Dest/{}"}}"#,
                n, n
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/Dest" })))
        .with_status(200)
        .with_body(format!(
            r#"{{"entries":[{}],"cursor":"c","has_more":false}}"#,
            entries
        ))
        .create()
}

/// One round trip of conflict detection that represents "a same-named (file) item exists at the
/// destination".
fn conflict_probe(server: &mut Server, api_path: &str, size: u64) -> mockito::Mock {
    let name = api_path.rsplit('/').next().unwrap_or_default().to_string();
    server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({ "path": api_path })))
        .with_status(200)
        .with_body(format!(
            r#"{{".tag":"file","name":"{}","path_display":"{}","size":{},"server_modified":"2026-01-01T00:00:00Z"}}"#,
            name, api_path, size
        ))
        .create()
}

/// An overwrite is done in the order "transfer under a temporary name → delete the existing one →
/// rename to the target name".
///
/// These are three steps because Dropbox's copy_v2 / move_v2 have no replace equivalent, but the
/// point is that **the deletion comes only after the transfer succeeds** (review finding P1).
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    let dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    // Fetch the copy source exactly once as well, for the comparison material (#801).
    let src_probe = conflict_probe(&mut server, "/Src/a.txt", 9).expect(1);
    // The enumeration of the destination, to see whether the temporary name is free.
    let _listing = dest_listing(&mut server, &["a.txt"]);
    // (1) Transfer under the temporary name (at this point the existing item has not been touched
    // yet).
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "to_path": "/Dest/a.txt.nextfiler-replacing",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt.nextfiler-replacing"}}"#)
        .expect(1)
        .create();
    // (2) Look it up again under the temporary name to confirm it was placed.
    let placed = conflict_probe(&mut server, "/Dest/a.txt.nextfiler-replacing", 9).expect(1);
    // (3) Only here is the existing item deleted.
    let delete = server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": "/Dest/a.txt" })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .expect(1)
        .create();
    // (4) Rename the temporary name to the target name.
    let rename = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Dest/a.txt.nextfiler-replacing",
            "to_path": "/Dest/a.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    dest_probe.assert();
    src_probe.assert();
    copy.assert();
    placed.assert();
    delete.assert();
    rename.assert();
    assert!(
        conflict.overwrote(),
        "since it overwrote, the record that removes it from Undo must be set (#560)"
    );
}

/// **If the transfer fails, the existing item is not deleted** (review finding P1).
///
/// With an implementation that deletes first, when the transfer fails because of an expired
/// authentication, a network failure or quota, only the existing item is lost. Approving an
/// overwrite is not approving "it may vanish if the transfer fails".
#[test]
fn copy_items_overwrite_keeps_existing_when_transfer_fails() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _listing = dest_listing(&mut server, &["a.txt"]);
    // The transfer to the temporary name fails (assuming quota exceeded and the like).
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(507)
        .with_body(r#"{"error_summary":"insufficient_space/..."}"#)
        .expect(1)
        .create();
    let delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(
        res.is_err(),
        "a failed transfer is returned as an error as is"
    );
    copy.assert();
    delete.assert();
}

/// If "Skip" is chosen, not a single request is sent.
#[test]
fn copy_items_skip_leaves_destination_untouched() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .expect(0)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// The material for "unverified" in the post-copy verification (#1387) is **only the items that
/// were actually sent**. If items skipped because of a conflict were included too, something that
/// was not carried would become a problem row.
///
/// It fails under a mutation that includes all items (`a.txt` would be in `server_copied` even
/// though it was skipped).
#[test]
fn copied_items_exclude_skipped_conflicts() {
    let mut server = Server::new();
    // a.txt is at the destination = skipped. b.txt is not = sent.
    let _a_dest = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _a_src = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _b_dest = no_conflict_probe(&mut server, "/Dest/b.txt");
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/b.txt",
            "to_path": "/Dest/b.txt",
        })))
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"b.txt","path_display":"/Dest/b.txt"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (outcome, res) = fs.copy_items_partial(
        &[home_url("Src/a.txt"), home_url("Src/b.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
        true,
    );

    assert!(res.is_ok(), "{res:?}");
    copy.assert();
    assert_eq!(outcome.server_copied, Some(vec![home_url("Src/b.txt")]));
}

/// "Cancel" stops the whole operation with `OperationCancelled`.
#[test]
fn copy_items_cancel_aborts_operation() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "{:?}",
        res
    );
    copy.assert();
}

/// "Keep both" copies to the alternate name decided by `resolve_duplicate_name` (`a.txt` →
/// `a~1.txt`). Whether a name is free is decided by enumerating the destination folder exactly
/// once.
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let listing = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "path": "/Dest",
        })))
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}],"cursor":"c","has_more":false}"#,
        )
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a~1.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a~1.txt","path_display":"/Dest/a~1.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    listing.assert();
    copy.assert();
    assert!(
        !conflict.overwrote(),
        "the existing item was kept, so no overwrite record is set (not removed from Undo)"
    );
}

/// "Keep both" for a move is also one round trip. The alternate name goes into the `to_path` of
/// `move_v2` (move and rename are not split).
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let _src_probe = conflict_probe(&mut server, "/Src/a.txt", 9);
    let _listing = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(
            r#"{"entries":[{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}],"cursor":"c","has_more":false}"#,
        )
        .create();
    let mv = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/a.txt",
            "to_path": "/Dest/a~1.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a~1.txt","path_display":"/Dest/a~1.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.move_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    mv.assert();
}

/// An overwrite with a folder on either side sends nothing that changes the server, notes the reason
/// for the list, and goes on with the next item (#3423). It would delete a file for a folder that has
/// its name, or an existing folder along with its contents.
///
/// Fails when: a pair reaches the temporary name + delete (or `copy_v2` / `move_v2` at all), or the
/// refusal ends the transfer.
#[test]
fn an_overwrite_with_a_folder_is_refused_and_the_rest_is_carried() {
    fn item(server: &mut Server, api_path: &str, tag: &str) -> mockito::Mock {
        server
            .mock("POST", "/files/get_metadata")
            .match_body(Matcher::Json(serde_json::json!({ "path": api_path })))
            .with_status(200)
            .with_body(format!(
                r#"{{".tag":"{tag}","name":"x","path_display":"{api_path}"}}"#
            ))
            .create()
    }
    let other_kind = crate::domain::file_system::FailureDetail::other_kind();
    let unsupported = crate::domain::file_system::FailureDetail::of(
        &AppError::OverwriteUnsupported("x".to_string()),
    );
    for is_move in [false, true] {
        for (source, existing, reason) in [
            ("folder", "file", &other_kind),
            ("file", "folder", &other_kind),
            ("folder", "folder", &unsupported),
        ] {
            let mut server = Server::new();
            let _src = item(&mut server, "/Src/x", source);
            let _existing = item(&mut server, "/Dest/x", existing);
            let _free = no_conflict_probe(&mut server, "/Dest/ok.txt");
            let delete = server.mock("POST", "/files/delete_v2").expect(0).create();
            let verb = if is_move {
                "/files/move_v2"
            } else {
                "/files/copy_v2"
            };
            let touched = server
                .mock("POST", verb)
                .match_body(Matcher::PartialJson(
                    serde_json::json!({ "from_path": "/Src/x" }),
                ))
                .expect(0)
                .create();
            let carried = server
                .mock("POST", verb)
                .match_body(Matcher::PartialJson(serde_json::json!({
                    "from_path": "/Src/ok.txt",
                    "to_path": "/Dest/ok.txt",
                })))
                .with_status(200)
                .with_body(r#"{"metadata":{".tag":"file","name":"ok.txt"}}"#)
                .expect(1)
                .create();

            let fs = create_test_fs(&server.url());
            let noop = NoopJobUiDelegate;
            let mut conflict = ConflictResolver::with_unattended(
                &noop,
                true,
                crate::domain::job_ui::UnattendedPolicy::Overwrite,
            );
            let srcs = [home_url("Src/x"), home_url("Src/ok.txt")];
            let dest = home_url("Dest");
            if is_move {
                fs.move_items(&srcs, None, None, &dest, None, &mut conflict, None, None)
            } else {
                fs.copy_items(&srcs, None, None, &dest, None, &mut conflict, None, None)
            }
            .expect("a refusal does not end the transfer");

            let case = format!("{source} onto {existing}, move={is_move}");
            carried.assert();
            touched.assert();
            delete.assert();
            let [refused] = conflict.refused() else {
                panic!("{case}: {:?}", conflict.refused());
            };
            assert_eq!(
                (&refused.src, &refused.detail),
                (&srcs[0], reason),
                "{case}"
            );
            assert!(!conflict.overwrote(), "{case}: nothing was overwritten");
        }
    }
}

/// The path construction for conflict detection joins **after encoding the segments**, following
/// the path convention at the FS boundary.
///
/// It makes a difference when the actual name contains a sequence that looks like a `%` escape
/// (joining `50%20off.txt` as is turns it into `50 off.txt` in the decoding on the `get_metadata`
/// side, and a same-named item at the destination is mistaken; the same trap as #765).
#[test]
fn copy_items_encodes_the_name_when_probing_for_conflicts() {
    let mut server = Server::new();
    let probe = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(serde_json::json!({
            "path": "/Dest/50%20off.txt",
        })))
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..."}"#)
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"50%20off.txt","path_display":"/Dest/50%20off.txt"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let names = vec!["50%20off.txt".to_string()];
    fs.copy_items(
        &[home_url("Src/50%2520off.txt")],
        Some(&names),
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    probe.assert();
    copy.assert();
}

/// After "Overwrite" has been confirmed with "Apply to all remaining files"
/// (`needs_conflict_info()` is false), the copy source is fetched exactly once: not for the comparison
/// material, but for its kind, because only a file may replace the existing one (#3423).
#[test]
fn copy_items_reads_the_source_kind_once_when_not_asking() {
    let mut server = Server::new();
    let _dest_probe = conflict_probe(&mut server, "/Dest/a.txt", 2);
    let src_probe = conflict_probe(&mut server, "/Src/a.txt", 9).expect(1);
    let _listing = dest_listing(&mut server, &["a.txt"]);
    let _placed = conflict_probe(&mut server, "/Dest/a.txt.nextfiler-replacing", 9);
    let _delete = server
        .mock("POST", "/files/delete_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();
    let _rename = server
        .mock("POST", "/files/move_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt","path_display":"/Dest/a.txt"}}"#)
        .create();
    let copy = server
        .mock("POST", "/files/copy_v2")
        .with_status(200)
        .with_body(r#"{"metadata":{".tag":"file","name":"a.txt.nextfiler-replacing"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    // `preapproved` is "overwrite approved in advance" = the state in which nothing is asked from
    // then on (#940).
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::preapproved(&noop);
    fs.copy_items(
        &[home_url("Src/a.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    src_probe.assert();
    copy.assert();
}

// ─── URL decoding of the destination name (#1161) ──────────────────────────────────────────
//
// Each segment of a Dropbox path at the FS boundary is already encoded by `path_display_to_url`
// (`My File.txt` → `My%20File.txt`), but the contract is that the `from_path` / `to_path` of
// `copy_v2` / `move_v2` are sent as decoded API paths. Joining `src.file_name()` as is would leave
// only `to_path` encoded, and a file named `My%20File.txt` would be created at the destination.
// The same type as #765, which fell into the same trap with the progress display name.

#[test]
fn copy_items_decodes_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/My File.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        // A space is "%20" in a boundary path. The destination must also be the actual name
        // ("My File.txt").
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/My File.txt",
            "to_path": "/Dest/My File.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"My File.txt","path_display":"/Dest/My File.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/My%20File.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn copy_items_decodes_non_ascii_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/日本語.txt");
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/日本語.txt",
            "to_path": "/Dest/日本語.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"日本語.txt","path_display":"/Dest/日本語.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        &[home_url("Src/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn move_items_decodes_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/My File.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/My File.txt",
            "to_path": "/Dest/My File.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"My File.txt","path_display":"/Dest/My File.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/My%20File.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");
    m.assert();
    probe.assert();
}

#[test]
fn move_items_decodes_non_ascii_destination_name() {
    let mut server = Server::new();
    let probe = no_conflict_probe(&mut server, "/Dest/日本語.txt");
    let m = server
        .mock("POST", "/files/move_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Src/日本語.txt",
            "to_path": "/Dest/日本語.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"日本語.txt","path_display":"/Dest/日本語.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        &[home_url("Src/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt")],
        None,
        None,
        &home_url("Dest"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("move should succeed");
    m.assert();
    probe.assert();
}

/// The route where an alternate name (`new_name`) is passed **uses it as is, without inserting a
/// decode** (#1161).
///
/// The alternate name passed by `duplicate_item` / "Keep both" is already an actual name, so
/// decoding it together here would break a legitimate file name that contains `%`. The alternate
/// name side gets `%20`, **which would become something else if decoded**, and the source path
/// side gets `%25` (= the `%` of an actual name), to check that "the destination passes through
/// and the source path is decoded" both hold at the same time.
#[test]
fn duplicate_item_uses_supplied_name_verbatim() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/copy_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            // The "%25" of the source path goes back to the "%" of the actual name.
            "from_path": "/Work/100%.txt",
            // The "%20" of the alternate name is not turned back into a space (a file named
            // "Q1%20FY24.txt" can be created).
            "to_path": "/Work/Q1%20FY24.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"Q1%20FY24.txt","path_display":"/Work/Q1%20FY24.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    fs.duplicate_item(
        &home_url("Work/100%25.txt"),
        &home_url("Ignored"),
        "Q1%20FY24.txt",
        None,
        None,
    )
    .1
    .expect("duplicate should succeed");
    m.assert();
}

#[test]
fn duplicate_item_copies_into_src_parent() {
    let mut server = Server::new();
    // duplicate_parent uses src.parent(), so the copy destination is /Work.
    let m = server
        .mock("POST", "/files/copy_v2")
        // The duplicate destination is under src.parent()="/Work" plus new_name. dest_dir="/Ignored"
        // is not used.
        .match_body(Matcher::PartialJson(serde_json::json!({
            "from_path": "/Work/a.txt",
            "to_path": "/Work/a copy.txt",
        })))
        .with_status(200)
        .with_body(
            r#"{"metadata":{".tag":"file","name":"a copy.txt","path_display":"/Work/a copy.txt"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    // dest_dir is ignored by a hierarchical-path provider, and src.parent() is adopted.
    fs.duplicate_item(
        &home_url("Work/a.txt"),
        &home_url("Ignored"),
        "a copy.txt",
        None,
        None,
    )
    .1
    .expect("duplicate should succeed");
    m.assert();
}

// ─── Download (reader, content API) ─────────────────────────────────────

#[test]
fn open_read_streams_download_body() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/download")
        // The contract is that the path to download is passed in the Dropbox-API-Arg header.
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""path":"/Work/a\.txt""#.to_string()),
        )
        .with_status(200)
        .with_body("hello dropbox")
        .create();

    let fs = create_test_fs(&server.url());
    let mut reader = fs
        .open_read(&home_url("Work/a.txt"))
        .expect("open_read should succeed");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello dropbox");
    m.assert();
}

// ─── Upload (writer, content API) ──────────────────────────────────────

/// A small file (< 4MB) is sent by a simple upload without opening a session.
///
/// The flush of `DropboxWriter` does `block_on` on its own current-thread runtime, so run it in an
/// ordinary `#[test]` with no existing runtime (plus the synchronous `Server`).
#[test]
fn open_write_small_uses_simple_upload() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        // A simple upload passes the destination path plus mode=overwrite in Dropbox-API-Arg.
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/a\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"overwrite""#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"a.txt","path_display":"/a.txt","size":5}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("a.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    writer.write_all(b"hello").expect("write should succeed");
    writer.flush().expect("flush should upload");
    drop(writer);

    m.assert();
}

/// Even for a 0-byte file, a simple upload is sent exactly once (#1080).
///
/// Dropbox does not require creating the actual item before writing
/// (`requires_create_before_write` is false), so without sending here, copying a 0-byte file would
/// be treated as a success while no file is created on the Dropbox side. `flush` is also called
/// from `Drop`, so `expect(1)` also confirms that a second overwrite with an empty body does not
/// happen.
#[test]
fn open_write_empty_file_uploads_once() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""path":"/empty\.txt""#.to_string()),
                Matcher::Regex(r#""mode":"overwrite""#.to_string()),
            ]),
        )
        // State the length explicitly even for a zero-length body (reqwest does not attach it).
        .match_header("content-length", "0")
        .expect(1)
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"empty.txt","path_display":"/empty.txt","size":0}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("empty.txt"), Some(0), None, None)
        .expect("open_write should succeed");
    // Flush without writing a single byte (the route when a 0-byte file is copied).
    writer.flush().expect("flush should upload an empty file");
    drop(writer);

    m.assert();
}

/// A writer to which not a single byte was written and which never went through an explicit
/// `flush()` sends nothing on `Drop` (#1080).
///
/// `cross_fs_copy_items` performs the cancellation check and `reader.read()` right after creating
/// the writer and before the first `write`, so if it is interrupted there, the unused writer is
/// `Drop`ped. Sending an empty body here would, because of `mode: overwrite`, **make the
/// destination 0 bytes just by interrupting an overwrite copy onto an existing file**. Only an
/// explicit `flush()` is allowed to finalize an empty file.
#[test]
fn open_write_unused_writer_sends_nothing_on_drop() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .expect(0)
        .with_status(200)
        .create();

    let fs = create_test_fs(&server.url());
    let writer = fs
        .open_write(&home_url("victim.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    // Discard it without writing or flushing (the route interrupted by cancellation or a read
    // failure).
    drop(writer);

    m.assert();
}

/// Even if the upload fails, `Drop` does not resend an empty body (#1080).
///
/// `flush` is also called from `Drop`. If "has it been sent even once" were set **only on
/// success**, the second `flush` from `Drop` after a failed transfer would send an empty body, and
/// a 0-byte file would appear at the destination that should have failed. That the send happens
/// exactly once is verified with `expect(1)` (if a second one went out, the `assert` would fail
/// with 2 received).
#[test]
fn open_write_failure_does_not_resend_empty_body_on_drop() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .expect(1)
        .with_status(500)
        .with_body("upstream error")
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("fail.txt"), Some(5), None, None)
        .expect("open_write should succeed");
    writer.write_all(b"hello").expect("write should buffer");
    writer.flush().expect_err("flush should surface the 500");
    drop(writer);

    m.assert();
}

/// Data over 4MB switches to an Upload Session (start → append_v2 → finish).
///
/// Writing 5MB twice calls start on the first, append_v2 on the second, and finish on flush.
#[test]
fn open_write_large_uses_upload_session() {
    let mut server = Server::new();
    let start = server
        .mock("POST", "/files/upload_session/start")
        // Starting the session sends close=false (appending continues).
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""close":false"#.to_string()),
        )
        .with_status(200)
        .with_body(r#"{"session_id":"SID"}"#)
        .create();
    // The contract is that the append of the second chunk puts into the cursor the session_id
    // obtained at start and the offset already uploaded up to just before (one chunk =
    // 4194304).
    let append = server
        .mock("POST", "/files/upload_session/append_v2")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""session_id":"SID""#.to_string()),
                Matcher::Regex(r#""offset":4194304"#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body("")
        .create();
    // finish sends the cumulative offset (two chunks = 8388608) and the commit destination path.
    let finish = server
        .mock("POST", "/files/upload_session/finish")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::AllOf(vec![
                Matcher::Regex(r#""session_id":"SID""#.to_string()),
                Matcher::Regex(r#""offset":8388608"#.to_string()),
                Matcher::Regex(r#""path":"/big\.bin""#.to_string()),
            ]),
        )
        .with_status(200)
        .with_body(r#"{".tag":"file","name":"big.bin","path_display":"/big.bin"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut writer = fs
        .open_write(&home_url("big.bin"), Some(10 * 1024 * 1024), None, None)
        .expect("open_write should succeed");
    let chunk = vec![b'x'; 5 * 1024 * 1024];
    writer
        .write_all(&chunk)
        .expect("first write should succeed");
    writer
        .write_all(&chunk)
        .expect("second write should succeed");
    writer.flush().expect("flush should finish the session");
    drop(writer);

    start.assert();
    append.assert();
    finish.assert();
}

/// Dropbox's `files/delete_v2` sends to the trash, so permanent deletion is not declared (#862).
#[test]
fn test_does_not_declare_permanent_delete() {
    assert!(!DropboxProvider::create().deletes_permanently());
}

/// Dropbox's `delete_v2` sends to the trash, and a file can be restored by ID and a folder by the
/// contents noted down before the deletion as the key (#2751), so "sent to the trash restorably"
/// is declared (#2713).
#[test]
fn test_declares_restorable_trash() {
    assert!(DropboxProvider::create().trashes_restorably());
}

// ─── Restoring from the trash (#2713) ────────────────────────────────────────────────

fn mock_delete(server: &mut Server, path: &str, body: &str) -> mockito::Mock {
    server
        .mock("POST", "/files/delete_v2")
        .match_body(Matcher::Json(serde_json::json!({ "path": path })))
        .with_status(200)
        .with_body(body)
        .create()
}

/// Deleting a file uses the `id` of the response as the key (`trash`) and leaves the original URL
/// in `src`.
#[test]
fn trash_one_file_returns_id_key() {
    let mut server = Server::new();
    let _d = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","rev":"015","name":"a.txt"}}"#,
    );
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete");
    assert_eq!(
        trashed,
        vec![TrashedItem {
            src: home_url("a.txt"),
            trash: PathBuf::from("id:AXa"),
        }]
    );
}

// ─── Sending a folder to the trash and restoring it (#2751) ──────────────────────────────────

/// One page returned for the origin `path` of `list_folder {recursive}`.
fn mock_tree(server: &mut Server, path: &str, entries: serde_json::Value) -> mockito::Mock {
    server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": path, "recursive": true }),
        ))
        .with_status(200)
        .with_body(
            serde_json::json!({ "entries": entries, "cursor": "c", "has_more": false }).to_string(),
        )
        .create()
}

fn tree_entry(tag: &str, lower: &str, name: &str, id: &str, rev: &str) -> serde_json::Value {
    serde_json::json!({ ".tag": tag, "path_lower": lower, "name": name, "id": id, "rev": rev })
}

/// `/d` = { a.txt (id:A / rev 1), E/ (empty) }
fn d_tree() -> serde_json::Value {
    serde_json::json!([
        tree_entry("folder", "/d", "d", "id:D", ""),
        tree_entry("file", "/d/a.txt", "a.txt", "id:A", "1"),
        tree_entry("folder", "/d/e", "E", "id:E", ""),
    ])
}

fn d_key() -> PathBuf {
    super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![super::folder_trash::ManifestFile {
            rel: "a.txt".into(),
            id: "id:A".into(),
            rev: "1".into(),
        }],
        empty_dirs: vec!["E".into()],
    }
    .encode()
}

const FOLDER_DELETED: &str = r#"{"metadata":{".tag":"folder","id":"id:D","name":"d"}}"#;
const NOT_FOLDER_409: &str = r#"{"error_summary":"path/not_folder/..","error":{".tag":"path"}}"#;

/// For a folder, the items under it are noted down **before** the deletion, and that note becomes
/// the key.
/// Fails when: nothing is noted down (it stays a record that cannot be undone) / an empty folder
/// does not appear in the note.
#[test]
fn trash_one_folder_records_manifest_key() {
    let mut server = Server::new();
    let _t = mock_tree(&mut server, "/d", d_tree());
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("d")], None, None, None, None)
        .expect("delete");
    assert_eq!(
        trashed,
        vec![TrashedItem {
            src: home_url("d"),
            trash: d_key(),
        }]
    );
}

/// Deleting a file only gets `not_folder` back from the enumeration, and the key stays the id as
/// before.
/// Fails when: `not_folder` is treated as an enumeration failure and the deletion is stopped too /
/// the key changes.
#[test]
fn trash_one_file_probes_not_folder_and_returns_id_key() {
    let mut server = Server::new();
    let probe = mock_post(&mut server, "/files/list_folder", 409, NOT_FOLDER_409, 1);
    let _d = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","name":"a.txt"}}"#,
    );
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("a.txt")], None, None, None, None)
        .expect("delete");
    probe.assert();
    assert_eq!(trashed[0].trash, PathBuf::from("id:AXa"));
}

/// A folder whose number of round trips exceeds the limit is not noted down (the deletion stays
/// without material). The deletion itself is performed.
/// Fails when: it is noted down even over the limit / the deletion is stopped.
#[test]
fn trash_one_folder_over_limit_returns_none() {
    let mut server = Server::new();
    let mut entries = vec![tree_entry("folder", "/d", "d", "id:D", "")];
    for i in 0..=super::folder_trash::MAX_RESTORE_UNITS {
        entries.push(tree_entry(
            "file",
            &format!("/d/f{i}"),
            &format!("f{i}"),
            &format!("id:{i}"),
            "1",
        ));
    }
    let _t = mock_tree(&mut server, "/d", serde_json::Value::Array(entries));
    let delete = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.delete_items_partial(&[home_url("d")], None, None, None, None);
    result.expect("delete");
    delete.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![home_url("d")]);
}

/// Even if the enumeration fails, the deletion is performed, and that folder gets no key (a record
/// that cannot be undone).
/// Fails when: an enumeration failure stops the deletion too.
#[test]
fn trash_one_listing_failure_still_deletes() {
    let mut server = Server::new();
    let _t = mock_post(&mut server, "/files/list_folder", 500, "oops", 1);
    let delete = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.delete_items_partial(&[home_url("d")], None, None, None, None);
    result.expect("delete");
    delete.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![home_url("d")]);
}

/// Deleting one file plus one folder for which a note could be taken puts both into the material
/// (it can be undone).
/// Fails when: a deletion that includes a folder still cannot be undone, as before.
#[test]
fn delete_items_with_folder_has_material() {
    let mut server = Server::new();
    let _probe = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "/a.txt" }),
        ))
        .with_status(409)
        .with_body(NOT_FOLDER_409)
        .create();
    let _t = mock_tree(&mut server, "/d", d_tree());
    let _f = mock_delete(
        &mut server,
        "/a.txt",
        r#"{"metadata":{".tag":"file","id":"id:AXa","name":"a.txt"}}"#,
    );
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let paths = [home_url("a.txt"), home_url("d")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    result.expect("delete");
    assert_eq!(
        outcome
            .trashed
            .iter()
            .map(|t| t.trash.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("id:AXa"), d_key()]
    );
}

fn restore_folder(
    fs: &DropboxFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("d"),
            trash: d_key(),
        }],
        None,
        None,
        None,
    )
}

fn mock_restore(
    server: &mut Server,
    path: &str,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": path, "rev": "1" }),
        ))
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

fn mock_mkdir(server: &mut Server, path: &str, expect: usize) -> mockito::Mock {
    server
        .mock("POST", "/files/create_folder_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": path })))
        .with_status(200)
        .with_body(r#"{"metadata":{"name":"E","id":"id:NEW"}}"#)
        .expect(expect)
        .create()
}

/// If the original location is free, the files are restored with the noted rev and the empty
/// folders are recreated.
/// Fails when: the rev is mixed up / an empty folder does not come back / the results are not
/// returned by key.
#[test]
fn untrash_folder_restores_files_by_recorded_rev_and_recreates_empty_dirs() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("restore");
    restore.assert();
    mkdir.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// If a same-named folder containing the user's files exists at the original location, nothing is
/// called (`files/restore` merges into it, and silently overwrites a same-named file;
/// measurement).
/// Fails when: it merges into or overwrites the user's folder.
#[test]
fn untrash_folder_with_foreign_file_is_conflict_without_restore() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/a.txt", "a.txt", "id:OTHER", "9"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    restore.assert();
    mkdir.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// For the continuation of a partial restore (only ids from the note are live), only the missing
/// ones are restored.
/// Fails when: an already restored file is restored again (by measurement a source of duplicates
/// and overwrites).
#[test]
fn untrash_folder_resumes_restoring_only_missing() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/a.txt", "a.txt", "id:A", "2"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("resume");
    restore.assert();
    mkdir.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// `in_progress` (accepted but not finished) is not made a failure; wait until it is live with the
/// same id. restore is not called again.
/// Fails when: `in_progress` is treated as a failure / it is called again and makes a duplicate.
#[test]
fn untrash_folder_in_progress_waits_until_live() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"in_progress/","error":{".tag":"in_progress"}}"#,
        1,
    );
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:A"}"#,
        1,
    );
    let _mkdir = mock_mkdir(&mut server, "/d/E", 1);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    result.expect("restored after in_progress");
    restore.assert();
    assert_eq!(outcome.restored, vec![d_key()]);
}

/// If the wait runs out, stop with an error and keep the record (do not make it gone). restore is
/// not called again.
/// Fails when: the cut-off makes it gone and discards the record / it is called again.
#[test]
fn untrash_folder_in_progress_times_out_and_stops() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"in_progress/","error":{".tag":"in_progress"}}"#,
        1,
    );
    let _meta = server
        .mock("POST", "/files/get_metadata")
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create();
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    restore.assert();
    mkdir.assert();
    assert!(matches!(result, Err(AppError::DropboxError(_))));
    // The give-up error names the path that is still being restored.
    let m = result.unwrap_err().to_string();
    assert!(
        m.contains(&ErrorDetail::key("error-detail-restore-in-progress").to_string()),
        "{m}"
    );
    assert!(m.contains("a.txt"), "{m}");
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// If no file can be restored any more, gone. Do not recreate only an empty container.
/// Fails when: the record squats at the top of Undo / only the empty folders are created.
#[test]
fn untrash_folder_all_gone_is_path_not_found() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let _restore = mock_restore(
        &mut server,
        "/d/a.txt",
        409,
        r#"{"error_summary":"invalid_revision/..","error":{}}"#,
        1,
    );
    let mkdir = mock_post(&mut server, "/files/create_folder_v2", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    mkdir.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![d_key()]);
}

fn restore_key(
    fs: &DropboxFileSystem,
    key: PathBuf,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("d"),
            trash: key,
        }],
        None,
        None,
        None,
    )
}

/// If a file squats at the original location, nothing is called. Fails when: it tries to restore
/// under the file.
#[test]
fn untrash_folder_over_a_file_is_conflict() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOLDER_409, 1);
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (_, result) = restore_folder(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
}

/// The note of a folder with no contents is empty, and on restoring, the origin itself is
/// recreated.
/// Fails when: it creates nothing and returns success (the empty folder does not come back).
#[test]
fn untrash_empty_folder_recreates_the_folder_itself() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let mkdir = mock_mkdir(&mut server, "/d", 1);
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key.clone());
    result.expect("restore");
    mkdir.assert();
    assert_eq!(outcome.restored, vec![key]);
}

/// If a file squats at the position of an empty folder, `AlreadyExists`.
/// Fails when: `path/conflict/file` is treated as a success just like an existing folder.
#[test]
fn untrash_folder_empty_dir_blocked_by_a_file_is_conflict() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let _restore = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let _mkdir = mock_post(
        &mut server,
        "/files/create_folder_v2",
        409,
        r#"{"error_summary":"path/conflict/file/..","error":{".tag":"path"}}"#,
        1,
    );
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_folder(&fs);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "E"));
    assert!(outcome.restored.is_empty());
}

/// When only some files can no longer be restored, the rest are restored and it succeeds (the lost
/// ones are no longer in the Dropbox trash either).
/// Fails when: one missing item makes the whole gone and discards the record even for those that
/// could be restored / it stops midway.
#[test]
fn untrash_folder_partly_gone_restores_the_rest() {
    let mut server = Server::new();
    let _live = mock_post(&mut server, "/files/list_folder", 409, NOT_FOUND_409, 1);
    let restored = mock_restore(&mut server, "/d/a.txt", 200, r#"{"id":"id:A"}"#, 1);
    let _gone = server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/d/b.txt", "rev": "2" }),
        ))
        .with_status(409)
        .with_body(r#"{"error_summary":"invalid_revision/..","error":{}}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![
            super::folder_trash::ManifestFile {
                rel: "a.txt".into(),
                id: "id:A".into(),
                rev: "1".into(),
            },
            super::folder_trash::ManifestFile {
                rel: "b.txt".into(),
                id: "id:B".into(),
                rev: "2".into(),
            },
        ],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key.clone());
    result.expect("partly restored");
    restored.assert();
    assert_eq!(outcome.restored, vec![key]);
}

/// The enumeration that takes the note reads on when `has_more`. Fails when: it notes down from
/// page 1 only (the items under it go missing).
#[test]
fn trash_one_folder_reads_every_page() {
    let mut server = Server::new();
    let _p1 = server
        .mock("POST", "/files/list_folder")
        .with_status(200)
        .with_body(
            serde_json::json!({
                "entries": [
                    tree_entry("folder", "/d", "d", "id:D", ""),
                    tree_entry("file", "/d/a.txt", "a.txt", "id:A", "1"),
                ],
                "cursor": "c1",
                "has_more": true,
            })
            .to_string(),
        )
        .create();
    let p2 = server
        .mock("POST", "/files/list_folder/continue")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "c1" })))
        .with_status(200)
        .with_body(
            serde_json::json!({
                "entries": [tree_entry("folder", "/d/e", "E", "id:E", "")],
                "cursor": "c2",
                "has_more": false,
            })
            .to_string(),
        )
        .expect(1)
        .create();
    let _d = mock_delete(&mut server, "/d", FOLDER_DELETED);
    let fs = create_test_fs(&server.url());
    let trashed = fs
        .delete_items(&[home_url("d")], None, None, None, None)
        .expect("delete");
    p2.assert();
    assert_eq!(trashed[0].trash, d_key());
}

/// Even an id from the note is not restored if it sits somewhere other than where the note says
/// (the user renamed it).
/// Fails when: "already restored" is read from the id alone, and the user's renamed `b.txt` is
/// overwritten by the restore of id:B (PR#2786 P2).
#[test]
fn untrash_folder_with_manifest_id_at_another_place_is_conflict() {
    let mut server = Server::new();
    let _live = mock_tree(
        &mut server,
        "/d",
        serde_json::json!([
            tree_entry("folder", "/d", "d", "id:NEWD", ""),
            tree_entry("file", "/d/b.txt", "b.txt", "id:A", "1"),
        ]),
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let key = super::folder_trash::FolderManifest {
        origin: "id:D".into(),
        files: vec![
            super::folder_trash::ManifestFile {
                rel: "a.txt".into(),
                id: "id:A".into(),
                rev: "1".into(),
            },
            super::folder_trash::ManifestFile {
                rel: "b.txt".into(),
                id: "id:B".into(),
                rev: "2".into(),
            },
        ],
        empty_dirs: vec![],
    }
    .encode();
    let (outcome, result) = restore_key(&fs, key);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "d"));
    assert!(outcome.restored.is_empty());
}

/// When two empty folders are restored together and only one conflicts, the results hold only the
/// key of the one that could be restored.
/// Fails when: both get the same key, and even the one that conflicted is reported as "restored"
/// (the whole history moves to the Redo side, and `Y` deletes the user's item. PR#2786 P1).
#[test]
fn restoring_two_empty_folders_reports_only_the_one_restored() {
    let mut server = Server::new();
    let _d = server
        .mock("POST", "/files/list_folder")
        .match_body(Matcher::PartialJson(serde_json::json!({ "path": "/d" })))
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create();
    let _e = mock_tree(
        &mut server,
        "/e",
        serde_json::json!([
            tree_entry("folder", "/e", "e", "id:NEWE", ""),
            tree_entry("file", "/e/user.txt", "user.txt", "id:USER", "9"),
        ]),
    );
    let mkdir = mock_mkdir(&mut server, "/d", 1);
    let empty = |origin: &str| {
        super::folder_trash::FolderManifest {
            origin: origin.into(),
            files: vec![],
            empty_dirs: vec![],
        }
        .encode()
    };
    let (kd, ke) = (empty("id:D"), empty("id:E"));
    assert_ne!(kd, ke);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.restore_trashed(
        &[
            TrashedItem {
                src: home_url("d"),
                trash: kd.clone(),
            },
            TrashedItem {
                src: home_url("e"),
                trash: ke,
            },
        ],
        None,
        None,
        None,
    );
    mkdir.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "e"));
    assert_eq!(outcome.restored, vec![kd]);
}

/// Cancellation is checked between the round trips inside a folder (because a single item can
/// take minutes).
/// Fails when: restore keeps being called without checking cancellation.
#[tokio::test]
async fn untrash_folder_stops_on_cancel() {
    use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
    use std::sync::atomic::AtomicBool;
    let mut server = Server::new_async().await;
    let _live = server
        .mock("POST", "/files/list_folder")
        .with_status(409)
        .with_body(NOT_FOUND_409)
        .create_async()
        .await;
    let restore = server
        .mock("POST", "/files/restore")
        .expect(0)
        .create_async()
        .await;
    let client = crate::infrastructure::http_client::new_client();
    let url = server.url();
    let http = CloudHttp {
        client: &client,
        upload_client: &client,
        transfer_client: &client,
        base_url: &url,
        token: "dummy_token",
    };
    let cancel = AtomicBool::new(true);
    let result = DropboxProvider::create()
        .untrash_one(&http, &home_url("d"), &d_key(), Some(&cancel))
        .await;
    restore.assert_async().await;
    assert!(matches!(result, Err(AppError::OperationCancelled)));
}

fn restore_item(
    fs: &DropboxFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[TrashedItem {
            src: home_url("a.txt"),
            trash: PathBuf::from("id:AXa"),
        }],
        None,
        None,
        None,
    )
}

fn mock_post(
    server: &mut Server,
    endpoint: &str,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", endpoint)
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

const NOT_FOUND_409: &str = r#"{"error_summary":"path/not_found/..","error":{".tag":"path"}}"#;

#[test]
fn untrash_restores_deleted_file() {
    let mut server = Server::new();
    let _meta = server
        .mock("POST", "/files/get_metadata")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/a.txt", "include_deleted": true }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"deleted","name":"a.txt"}"#)
        .create();
    let _revs = server
        .mock("POST", "/files/list_revisions")
        .match_body(Matcher::PartialJson(
            serde_json::json!({ "path": "id:AXa", "mode": "id" }),
        ))
        .with_status(200)
        .with_body(r#"{"entries":[{"rev":"015abc"}]}"#)
        .create();
    let restore = server
        .mock("POST", "/files/restore")
        .match_body(Matcher::Json(
            serde_json::json!({ "path": "/a.txt", "rev": "015abc" }),
        ))
        .with_status(200)
        .with_body(r#"{".tag":"file","id":"id:AXa"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    restore.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from("id:AXa")]);
}

/// If a different item is live at the original path, `files/restore` is not called (calling it
/// would silently overwrite).
/// Fails when: an implementation that overwrites.
#[test]
fn untrash_live_other_item_is_conflict_without_restore() {
    let mut server = Server::new();
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:OTHER","name":"a.txt"}"#,
        1,
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

#[test]
fn untrash_live_same_id_is_ok_without_restore() {
    let mut server = Server::new();
    let _meta = mock_post(
        &mut server,
        "/files/get_metadata",
        200,
        r#"{".tag":"file","id":"id:AXa","name":"a.txt"}"#,
        1,
    );
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    result.expect("already restored");
    restore.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from("id:AXa")]);
}

#[test]
fn untrash_revisions_not_found_is_path_not_found() {
    let mut server = Server::new();
    let _meta = mock_post(&mut server, "/files/get_metadata", 409, NOT_FOUND_409, 1);
    let _revs = mock_post(&mut server, "/files/list_revisions", 409, NOT_FOUND_409, 1);
    let restore = mock_post(&mut server, "/files/restore", 200, "{}", 0);
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    restore.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from("id:AXa")]);
}

#[test]
fn untrash_restore_invalid_revision_is_path_not_found() {
    let mut server = Server::new();
    let _meta = mock_post(&mut server, "/files/get_metadata", 409, NOT_FOUND_409, 1);
    let _revs = mock_post(
        &mut server,
        "/files/list_revisions",
        200,
        r#"{"entries":[{"rev":"015abc"}]}"#,
        1,
    );
    let _restore = mock_post(
        &mut server,
        "/files/restore",
        409,
        r#"{"error_summary":"invalid_revision/..","error":{}}"#,
        1,
    );
    let fs = create_test_fs(&server.url());
    let (outcome, result) = restore_item(&fs);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from("id:AXa")]);
}

// ─── External open (#858) ─────────────────────────────────────────────────────

/// Dropbox Web is built to open a folder and preview one item in it, so the item URL is shaped
/// into `…/home/{parent}?preview={name}`. No API round trip is needed.
#[test]
fn browser_url_points_at_the_file_preview() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs
        .browser_url(&PathBuf::from(
            "https://www.dropbox.com/home/Work/Reports/q4.xlsx",
        ))
        .unwrap();
    assert_eq!(
        url,
        "https://www.dropbox.com/home/Work/Reports?preview=q4.xlsx"
    );
}

/// Even for a file directly under the root, the parent becomes `…/home` and the shape does not
/// break.
#[test]
fn browser_url_handles_root_level_file() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let url = fs
        .browser_url(&PathBuf::from("https://www.dropbox.com/home/q4.xlsx"))
        .unwrap();
    assert_eq!(url, "https://www.dropbox.com/home?preview=q4.xlsx");
}

/// Dropbox has no direct Office link, so execution always falls to the browser route (#858).
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    assert!(
        fs.document_url(&PathBuf::from("https://www.dropbox.com/home/q4.xlsx"))
            .is_err()
    );
}

// ─── Server-side search (#1301) ──────────────────────────────────────────

/// A name search is sent to `files/search_v2` with **the base put in `options.path`** and
/// `filename_only` set.
///
/// If `options.path` is missing, the whole drive becomes the target, and files from unrelated
/// places line up even though the search was meant to be narrowed to a folder as the origin.
/// Looking at the results alone, this cannot be told apart from "there happened to be none", so it
/// is pinned by the request body.
#[test]
fn search_sends_the_base_folder_and_filename_only() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/search_v2")
        .match_body(Matcher::Json(serde_json::json!({
            "query": "report",
            "options": {
                "path": "/Work",
                "max_results": 200,
                "file_status": "active",
                "filename_only": true,
            },
        })))
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "report.txt",
                    "path_display": "/Work/Sub/report.txt", "size": 12,
                    "server_modified": "2026-01-02T03:04:05Z"}}}
               ], "has_more": false}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        &home_url("Work"),
        &SearchQuery::new("report"),
        &mut sink,
        None,
    )
    .expect("search should succeed");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // The path of the result is in the Web URL form. If this stayed an API path, it could be
    // neither opened nor enumerated.
    assert_eq!(sink.items[0].path, home_url("Work/Sub/report.txt"));
    assert_eq!(sink.items[0].size, 12);
}

/// `filename_only` is dropped only when `content:` is specified (= the body text is also made a
/// target of the index).
#[test]
fn search_enables_full_text_for_content_queries() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/search_v2")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "query": "needle",
            "options": { "filename_only": false },
        })))
        .with_status(200)
        .with_body(r#"{"matches": [], "has_more": false}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        &home_url(""),
        &SearchQuery::parse_omnibar_text("content:needle"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
}

/// While `has_more`, the cursor is advanced with `search/continue_v2`. If the cursor were ignored,
/// it would be cut off at page 1 and misread as "not found".
#[test]
fn search_follows_the_continuation_cursor() {
    let mut server = Server::new();
    let _p1 = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "a.txt", "path_display": "/a.txt"}}}
               ], "has_more": true, "cursor": "CUR"}"#,
        )
        .create();
    let _p2 = server
        .mock("POST", "/files/search/continue_v2")
        .match_body(Matcher::Json(serde_json::json!({ "cursor": "CUR" })))
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "b.txt", "path_display": "/b.txt"}}}
               ], "has_more": false}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url(""), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
}

/// A match with no actual item (`.tag` other than `metadata`) is discarded.
#[test]
fn search_skips_matches_without_metadata() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "deleted"}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "ok.txt", "path_display": "/ok.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url(""), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// **The "Location" column also appears for server-side search results** (#1301 × #1303).
///
/// The location is built from the parent part of `path_display` with the origin's portion dropped.
/// Three cases are lined up: directly under the origin (`None`), one level below, and outside the
/// origin. With only one, even an implementation that "always emits the parent's name" would be
/// green.
#[test]
fn search_results_carry_their_location_relative_to_the_base() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "direct.txt",
                    "path_display": "/Work/direct.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "nested.txt",
                    "path_display": "/Work/2024/Q1/nested.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "outside.txt",
                    "path_display": "/Workshop/outside.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(&home_url("Work"), &SearchQuery::new("txt"), &mut sink, None)
        .unwrap();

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
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // `/Work` is a prefix of `/Workshop`. Cutting without looking at the boundary gives
            // `shop`.
            ("outside.txt".to_string(), Some("Workshop".to_string())),
        ]
    );
}

/// **Even when the case of the origin and `path_display` differs, the location is made relative**
/// (review finding of #1301).
///
/// The origin comes from address input or a saved path and `path_display` from the server's
/// display spelling, so even for the same folder the case disagrees. For Dropbox,
/// `name_equivalence()` is `IgnoreCase`. If the comparison were case-sensitive, the location would
/// be `Work/Sub` instead of `Sub`.
#[test]
fn search_locations_ignore_case_differences_between_base_and_response() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/search_v2")
        .with_status(200)
        .with_body(
            r#"{"matches": [
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "direct.txt",
                    "path_display": "/Work/direct.txt"}}},
                 {"metadata": {".tag": "metadata", "metadata": {
                    ".tag": "file", "name": "nested.txt",
                    "path_display": "/Work/Sub/nested.txt"}}}
               ], "has_more": false}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = VecSink::default();
    // The origin is lowercase. The response is `Work`.
    fs.search(&home_url("work"), &SearchQuery::new("txt"), &mut sink, None)
        .unwrap();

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
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("Sub".to_string())),
        ]
    );
}

/// It declares that it cannot produce a display name (#1791).
///
/// A Dropbox boundary path is a URL whose segments are percent-encoded, so a name taken from it
/// cannot be used for display (the trait default `Path::file_name()` returned
/// `%E6%97%A5%E6%9C%AC%E8%AA%9E` as is, and the tab showed that spelling). To drop the caller down
/// to the domain side that holds the actual name (`VirtualPath::file_name()`), this is `None`.
#[test]
fn display_name_is_not_taken_from_the_encoded_boundary_path() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    assert_eq!(
        fs.get_display_name(&home_url("%E6%97%A5%E6%9C%AC%E8%AA%9E")),
        None
    );
    assert_eq!(fs.get_display_name(&home_url("My%20Work")), None);
    assert_eq!(fs.get_display_name(&home_url("")), None);
}

/// The boundary of the capability declaration. A condition with no word to send and an
/// empty-folder condition are not taken on and are yielded to the recursive scan.
#[test]
fn search_capability_requires_a_needle() {
    let fs = create_test_fs("https://api.dropboxapi.com/2");
    let base = home_url("Work");
    assert!(fs.supports_search(&base, &SearchQuery::new("report")));
    assert!(fs.supports_search(&base, &SearchQuery::parse_omnibar_text("content:needle")));
    assert!(!fs.supports_search(&base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(&base, &SearchQuery::parse_omnibar_text("x empty:folders")));
}

/// The declaration of timestamp change and the implementation are paired (#1846).
///
/// Dropbox does not fit the ID-based contract harness, but this single test needs no case
/// description, so the same one as Box / Google Drive is run. The Dropbox API v2 has no means to
/// set the modified time, so the declaration is `None` and the implementation is on the side of the
/// default `Err(Unsupported)`, and the two are paired.
#[tokio::test]
async fn timestamp_declaration_matches_implementation() {
    crate::infrastructure::rest_cloud_test_support::assert_timestamp_declaration_matches_implementation::<
        DropboxProvider,
    >("Dropbox", &home_url("a.txt"))
    .await;
}

// ─── create_file: exclusive creation (#2627) ────────────────────────────────────────

/// `strict_conflict: true` is carried. Without it, an existing item with identical (empty) content
/// gets a 200 with the existing metadata, and someone else's empty file is treated as if we had
/// created it (measurement 2026-10-13).
#[test]
fn create_file_sends_strict_conflict() {
    let mut server = Server::new();
    let m = server
        .mock("POST", "/files/upload")
        .match_header(
            "Dropbox-API-Arg",
            Matcher::Regex(r#""strict_conflict":true"#.to_string()),
        )
        .with_status(200)
        .with_body(r#"{"name":"a.txt","path_display":"/Work/a.txt","size":0}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    fs.create_file(&home_url("Work"), "a.txt", None)
        .expect("create_file should succeed");
    m.assert();
}

#[test]
fn create_file_maps_path_conflict_to_already_exists() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        .with_status(409)
        .with_body(r#"{"error_summary":"path/conflict/file/..","error":{".tag":"path"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .create_file(&home_url("Work"), "a.txt", None)
        .unwrap_err();
    assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
}

/// Another 409 such as `path/not_found` is not made `AlreadyExists`.
#[test]
fn create_file_does_not_map_other_409_to_already_exists() {
    let mut server = Server::new();
    let _m = server
        .mock("POST", "/files/upload")
        .with_status(409)
        .with_body(r#"{"error_summary":"path/not_found/..","error":{".tag":"path"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let err = fs
        .create_file(&home_url("Work"), "a.txt", None)
        .unwrap_err();
    assert!(matches!(err, AppError::DropboxError(_)), "{err:?}");
}

#[test]
fn declares_exclusive_create() {
    let server = Server::new();
    assert!(create_test_fs(&server.url()).supports_exclusive_create());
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
fn dropbox_upload_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, r#"{}"#));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let mut writer = fs
            .open_write(
                Path::new("https://www.dropbox.com/home/a.txt"),
                Some(5),
                None,
                None,
            )
            .map_err(|e| e.to_string())?;
        writer.write_all(b"hello").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("Dropbox simple upload: the slow reply should be waited for");
}

/// A delete the server works on for longer than the API client's idle limit must still succeed.
#[test]
fn dropbox_delete_v2_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, "{}"));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let token = fs.get_token().map_err(|e| e.to_string())?;
        let http = fs.http(&token);
        crate::infrastructure::async_utils::block_on_async(
            DropboxProvider::create().delete_one(&http, &home_url("a.txt")),
        )
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    });
    result.expect("Dropbox delete_v2: the slow reply should be waited for");
}

/// The upload-session route (start, then finish) carries the per-request deadline on every
/// request: with the size above one chunk, each of the two requests is answered after 2 s.
#[test]
fn dropbox_session_upload_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, r#"{"session_id":"S1"}"#));
    let (result, _) = finish_within_guard(move || {
        let fs = create_test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let size = 4 * 1024 * 1024 + 1;
        let mut writer = fs
            .open_write(&home_url("big.bin"), Some(size as u64), None, None)
            .map_err(|e| e.to_string())?;
        writer
            .write_all(&vec![b'x'; size])
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("Dropbox session upload: the slow replies should be waited for");
}
