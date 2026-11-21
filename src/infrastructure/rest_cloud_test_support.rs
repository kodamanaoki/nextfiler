//! A contract-test harness common to the flat-id REST providers (Box / Google Drive) (#711).
//!
//! After they were ported to [`RestCloudFileSystem`], tests of the same name and the same form
//! lined up in the `tests.rs` of Box and Google Drive. The bodies agreed all the way through
//! "queue one response on the mock server → call the provider or the file system once → check the
//! result"; the only differences were the URL patterns and the spelling of the JSON. That
//! spelling is dropped into [`RestCloudProviderCase`], and the contract side is unified here.
//!
//! Dropbox is also the same [`RestCloudFileSystem`], but it points at items by path rather than
//! by id, so it does not fit the contracts here (normalizing `scheme://{id}`, creation that
//! returns an id). **Only [`assert_timestamp_declaration_matches_implementation`], which needs no
//! case description, is common to the 3 providers**, because the correspondence between the
//! declaration and the implementation is a rule that does not depend on the shape of the
//! provider (#1846).
//!
//! Tests that share a name but are **not the same inside** are intentionally left in each
//! `tests.rs`. `test_resolve_virtual_path_fills_parent_chain` has a `VirtualPath` variant that
//! differs per provider and cannot be built or taken apart in common, and in
//! `test_resolve_existing_matches_name` Google Drive splits "not found" into a separate test and
//! the shape of the response also differs. Forcing them together would only add arguments and
//! branches, and it would become unreadable what is being promised.
//!
//! The split into a synchronous version and an asynchronous version is because the file-system
//! level API uses `block_on_async` internally. Calling it from inside a tokio runtime nests and
//! hangs, so only the provider-level [`assert_api_contract`] is made callable from
//! `#[tokio::test]`.

use crate::domain::auth::ServiceType;
use crate::domain::file_system::{FileType, collect_directory};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

// ─── Values the harness expects as fixed ──────────────────────────────────────
//
// The fixture bodies must spell out these ids / names / sizes.

/// The id and name of the folder put in the listing response.
const DIR_ID: &str = "11";
const DIR_NAME: &str = "docs";
/// The id, name and size of the file put in the listing response.
const FILE_ID: &str = "22";
const FILE_NAME: &str = "memo.txt";
const FILE_SIZE: u64 = 42;
/// The names the paging fixture returns on the 1st page and the 2nd page.
const PAGE1_NAME: &str = "a";
const PAGE2_NAME: &str = "b";
/// The id that `create_file` hands out.
const CREATED_FILE_ID: &str = "77";
/// The source id of `copy_one` and the name after the copy.
const COPY_SRC_ID: &str = "10";
const COPY_NEW_NAME: &str = "copy.txt";
/// The modification time of the source passed to `copy_one` (#1835). It is the epoch seconds of
/// `2001-02-03T04:05:06Z`, and what matters is that it is **a past that is told apart from the
/// transfer time at a glance** (with a value close to the current time, the check of the body
/// would pass even if the provider silently put in `now`).
fn modified_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106)
}
/// The date part of [`modified_time`]. The spelling (RFC 3339 / epoch seconds) differs per
/// provider, so the check of the body looks only at this.
const MODIFIED_DATE: &str = "2001-02-03";
/// The Unix seconds of [`modified_time`]. Used to check providers that carry the date in the
/// **query** (pCloud's `mtime=`).
const MODIFIED_EPOCH: &str = "981173106";
/// The bare id passed to `extract_file_id`.
const BARE_ID: &str = "ABC123";

/// The mock response for one endpoint.
pub struct EndpointFixture {
    /// The path to `POST` (passed to `mockito` as is, so an exact match).
    pub path: &'static str,
    /// The response status. The 201 / 200 of creation differs per provider.
    pub status: usize,
    /// The response body.
    pub body: &'static str,
}

/// A listing response that fits in one page.
pub struct ListPageFixture {
    /// A regular expression that matches the listing request.
    ///
    /// **Include even the requested field for the creation time (#1748).** mockito does not
    /// interpret `fields=` and returns the body as is, so unless the request is pinned on the URL
    /// side, the `created_at` / `createdTime` of the body can be read even if the field is
    /// dropped, and the test stays green. If it does not match, mockito returns 501, so the test
    /// fails.
    pub url_pattern: &'static str,
    /// The body that returns the folder [`DIR_ID`]/[`DIR_NAME`] and the file
    /// [`FILE_ID`]/[`FILE_NAME`]/[`FILE_SIZE`] in one page. Do not include a continuation cursor.
    pub body: &'static str,
    /// The modification time (UNIX seconds) that the body above declares for [`FILE_NAME`].
    ///
    /// The spelling and the time zone differ per provider (Box has an offset in `modified_at`,
    /// Google Drive has the Z of `modifiedTime`), so the expected value is held together with the
    /// body.
    pub file_modified_epoch: u64,
    /// The **creation time** (UNIX seconds; #1748) that the body above declares for
    /// [`FILE_NAME`].
    ///
    /// **Make it a different value from [`file_modified_epoch`](Self::file_modified_epoch).** With
    /// the same value, mixing up `created := last_modified` would stay green because the values
    /// match.
    pub file_created_epoch: u64,
}

/// A listing response split into 2 pages. One item per page, with the names
/// [`PAGE1_NAME`]/[`PAGE2_NAME`].
pub struct PaginationFixture {
    pub page1_pattern: &'static str,
    pub page1_body: &'static str,
    pub page2_pattern: &'static str,
    pub page2_body: &'static str,
}

/// The information for one provider passed to the harness.
pub struct RestCloudProviderCase {
    /// The provider name shown in failure messages (`"Box"` / `"Google Drive"`).
    pub label: &'static str,
    /// Used to build the `AuthConfig` (the BYO scheme needs a `client_secret`).
    pub service_type: ServiceType,
    /// The scheme prefix of the virtual path (`"box://"` / `"gdrive://"`).
    pub path_scheme: &'static str,
    /// The provider's `extract_file_id`. It is module-private, so it is received as a function
    /// pointer.
    pub extract_file_id: fn(&Path) -> String,
    /// The parent folder id of the listing (the root).
    pub root_id: &'static str,
    /// The parent folder id of the create / copy destination.
    pub write_parent_id: &'static str,
    pub list: ListPageFixture,
    pub pagination: PaginationFixture,
    pub create_file: EndpointFixture,
    pub copy_one: EndpointFixture,
}

impl RestCloudProviderCase {
    /// A virtual path in the `scheme://{id}` form.
    fn virtual_path(&self, id: &str) -> PathBuf {
        PathBuf::from(format!("{}{}", self.path_scheme, id))
    }
}

fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// Builds a file system with the mock server URL injected.
fn test_fs<P: CloudProvider>(case: &RestCloudProviderCase, url: &str) -> RestCloudFileSystem<P> {
    let auth_service = auth_service_with_token("dummy_token", case.service_type);
    RestCloudFileSystem::<P>::new(auth_service).with_base_url(url)
}

/// The contract called from a synchronous context (`#[test]`). It looks at pure functions and
/// the file-system level API.
pub fn assert_contract<P: CloudProvider>(case: &RestCloudProviderCase) {
    assert_extract_file_id(case);
    assert_list_directory_paginates::<P>(case);
}

/// The contract called from an asynchronous context (`#[tokio::test]`). It looks at the
/// provider-level unit operations.
pub async fn assert_api_contract<P: CloudProvider>(case: &RestCloudProviderCase) {
    assert_list_page_maps_entries::<P>(case).await;
    assert_create_file_returns_id::<P>(case).await;
    assert_copy_one_file::<P>(case).await;
    assert_timestamp_declaration_matches_implementation::<P>(
        case.label,
        &case.virtual_path(COPY_SRC_ID),
    )
    .await;
}

/// That the declaration of `timestamp_change_support()` and the implementation of
/// `update_modified_time` are a **pair** (#1846).
///
/// **It needs no case description, so Dropbox can call it too.** The other contracts of this
/// harness presuppose `scheme://{id}` and Dropbox does not fit them, but the correspondence
/// between the declaration and the implementation is a rule that does not depend on the shape of
/// the provider, so all 3 providers go through the same single one. Copying it into each
/// provider's `tests.rs` would bring back, on the test side, the "fix only one side and it
/// breaks" that we stepped on twice in #1828 and #1846.
///
/// Both sides are examined:
///
/// - The declaration is `None`: it returns `Err(AppError::Unsupported)` and **pays not a single
///   round trip** (the catch-all is watched with `expect(0)`). If it silently succeeded with
///   `Ok(())`, a route that called without reading the declaration would take it as "could be
///   changed" (the form that #1828 discarded in the connection file systems).
/// - The declaration is other than `None`: it **sends the given date and time along** and
///   succeeds. The spelling of the body differs per provider (Drive uses the RFC 3339 of
///   `modifiedTime`), so it only checks that [`MODIFIED_DATE`] appears somewhere in the body. An
///   implementation that sends without carrying it matches no catch-all and fails with 501.
pub async fn assert_timestamp_declaration_matches_implementation<P: CloudProvider>(
    label: &str,
    path: &Path,
) {
    use crate::domain::error::AppError;
    use crate::domain::file_system::TimestampSupport;

    // Cover every verb a provider might use. mockito matches the method exactly, so only the
    // path can be covered with `Matcher::Any`.
    const METHODS: [&str; 5] = ["GET", "PUT", "POST", "PATCH", "DELETE"];

    let declares_none = P::create().timestamp_change_support() == TimestampSupport::None;
    let mut server = Server::new_async().await;
    let mut mocks = Vec::new();
    for method in METHODS {
        let mock = server.mock(method, Matcher::Any);
        let mock = if declares_none {
            mock.expect(0)
        } else {
            mock.match_body(Matcher::Regex(MODIFIED_DATE.to_string()))
                .with_status(200)
                .with_body(PERMISSIVE_BODY)
        };
        mocks.push(mock.create_async().await);
        if !declares_none {
            // A catcher for providers that carry the date in the **query** (Unix seconds) rather
            // than the body (pCloud's `mtime=`). As with the date in the body, it only checks
            // that "the given date and time is carried in the request".
            mocks.push(
                server
                    .mock(method, Matcher::Regex(format!("mtime={MODIFIED_EPOCH}")))
                    .with_status(200)
                    .with_body(PERMISSIVE_BODY)
                    .create_async()
                    .await,
            );
        }
    }
    // A catcher for providers that look up the target's metadata before writing the modification
    // time (pCloud gets the parent and the name with `stat`). **Do not include it in the targets
    // of `any_mock_matched`** — merely hitting this does not mean the date and time was carried
    // (it would turn an implementation that only looks up and does not write green).
    let _lookup = if declares_none {
        None
    } else {
        Some(
            server
                .mock("GET", Matcher::Regex(r"^/stat\?".to_string()))
                .with_status(200)
                .with_body(PERMISSIVE_BODY)
                .create_async()
                .await,
        )
    };

    let url = server.url();
    let client = client();
    let provider = P::create();
    let result = provider
        .update_modified_time(
            &CloudHttp {
                client: &client,
                upload_client: &client,
                transfer_client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            path,
            modified_time(),
        )
        .await;

    if declares_none {
        assert!(
            matches!(result, Err(AppError::Unsupported)),
            "{label}: if the declaration is None, update_modified_time should return Unsupported: {result:?}"
        );
        for mock in mocks {
            mock.assert_async().await;
        }
    } else {
        result.unwrap_or_else(|e| {
            panic!("{label}: a provider that declared support should send the source's date and time: {e:?}")
        });
        assert!(
            any_mock_matched(&mocks).await,
            "{label}: update_modified_time sent no request at all"
        );
    }
}

/// The body that the catcher for the request writing the date and time returns. Box / Google
/// Drive / Dropbox do not read the body. pCloud looks at `result`, and takes `parentfolderid` and
/// `name` from `stat`.
const PERMISSIVE_BODY: &str =
    r#"{"result":0,"metadata":{"name":"probe.txt","parentfolderid":1,"fileid":10}}"#;

/// For [`assert_timestamp_declaration_matches_implementation`]. Whether any one of them matched.
async fn any_mock_matched(mocks: &[mockito::Mock]) -> bool {
    for mock in mocks {
        if mock.matched_async().await {
            return true;
        }
    }
    false
}

/// `extract_file_id` strips the scheme from a virtual path, and returns a bare id that arrives
/// via navigation as is (#462).
fn assert_extract_file_id(case: &RestCloudProviderCase) {
    let RestCloudProviderCase {
        label,
        extract_file_id,
        ..
    } = case;
    assert_eq!(
        extract_file_id(&case.virtual_path(BARE_ID)),
        BARE_ID,
        "{label}: should strip the scheme of the virtual path"
    );
    assert_eq!(
        extract_file_id(Path::new(BARE_ID)),
        BARE_ID,
        "{label}: a bare id should be a no-op"
    );
}

/// `list_page` converts the items of one page into `FileItem`s.
///
/// It looks at the distinction of folder / file, the size, the modification time, and down to the
/// virtual path. When all items fit in one page, it does not return a continuation cursor.
async fn assert_list_page_maps_entries<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(case.list.url_pattern.to_string()))
        .with_status(200)
        .with_body(case.list.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    let (items, next) = provider
        .list_page(
            &CloudHttp {
                client: &client,
                upload_client: &client,
                transfer_client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            Path::new(case.root_id),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: list_page should succeed: {e:?}"));

    assert_eq!(
        items.len(),
        2,
        "{label}: the 2 items of the response should come out as they are"
    );
    assert_eq!(items[0].name, DIR_NAME, "{label}");
    assert_eq!(
        items[0].file_type,
        FileType::Directory,
        "{label}: should be recognized as a folder"
    );
    assert_eq!(
        items[0].path,
        case.virtual_path(DIR_ID),
        "{label}: the path of the folder is also the real id with the scheme"
    );
    assert_eq!(items[1].name, FILE_NAME, "{label}");
    assert_eq!(
        items[1].file_type,
        FileType::File,
        "{label}: should be recognized as a file"
    );
    assert_eq!(items[1].size, FILE_SIZE, "{label}: should report the size");
    assert_eq!(
        items[1].last_modified,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(case.list.file_modified_epoch)),
        "{label}: the modification time should be interpreted down to the time zone and be the same instant in UTC"
    );
    assert_eq!(
        items[1].created,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(case.list.file_created_epoch)),
        "{label}: should carry the creation time (#1748)"
    );
    assert_ne!(
        items[1].created, items[1].last_modified,
        "{label}: the creation and modification times should be resolved separately (the fixture declares different times)"
    );
    assert_eq!(
        items[0].created, None,
        "{label}: an item that does not declare a creation time stays None (the column is `----`)"
    );
    assert_eq!(
        items[1].path,
        case.virtual_path(FILE_ID),
        "{label}: the path is the real id with the scheme"
    );
    assert_eq!(
        next, None,
        "{label}: there should be no continuation cursor once everything has been fetched"
    );
}

/// The all-page collection through the file system advances through pages until the continuation
/// cursor runs out and aggregates them (the generic loop + the provider-specific cursor).
fn assert_list_directory_paginates<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new();
    let _p0 = server
        .mock(
            "GET",
            Matcher::Regex(case.pagination.page1_pattern.to_string()),
        )
        .with_status(200)
        .with_body(case.pagination.page1_body)
        .create();
    let _p1 = server
        .mock(
            "GET",
            Matcher::Regex(case.pagination.page2_pattern.to_string()),
        )
        .with_status(200)
        .with_body(case.pagination.page2_body)
        .create();

    let fs = test_fs::<P>(case, &server.url());
    let items = collect_directory(&fs, Path::new(case.root_id))
        .unwrap_or_else(|e| panic!("{label}: pagination should collect all pages: {e:?}"));

    assert_eq!(items.len(), 2, "{label}: the 2 pages should be aggregated");
    assert_eq!(items[0].name, PAGE1_NAME, "{label}");
    assert_eq!(items[1].name, PAGE2_NAME, "{label}");
}

/// `create_file` creates an empty file and returns the new real id.
async fn assert_create_file_returns_id<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", case.create_file.path)
        .with_status(case.create_file.status)
        .with_body(case.create_file.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    let id = provider
        .create_file(
            &CloudHttp {
                client: &client,
                upload_client: &client,
                transfer_client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            Path::new(case.write_parent_id),
            "a.txt",
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: create_file should succeed: {e:?}"));

    assert_eq!(
        id,
        PathBuf::from(CREATED_FILE_ID),
        "{label}: should return the real id that the response handed out"
    );
}

/// `copy_one` duplicates a file. The source is passed as `scheme://{id}`.
async fn assert_copy_one_file<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", case.copy_one.path)
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = P::create();
    provider
        .copy_one(
            &CloudHttp {
                client: &client,
                upload_client: &client,
                transfer_client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            &case.virtual_path(COPY_SRC_ID),
            Path::new(case.write_parent_id),
            Some(COPY_NEW_NAME),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: copy_one should succeed for file: {e:?}"));

    // The endpoint contains the source id, so failing to strip the scheme makes it fail here.
    m.assert_async().await;

    assert_copy_one_carries_modified_time::<P>(case).await;
}

/// A provider that **declared** support for changing the modification time must put the source's
/// modification time that `copy_one` received into the request (#1835). However, **conversely, a
/// provider that declared that the server side keeps it on its own must not carry it** (#1847).
///
/// A server-side copy creates a new object, so by default, unless it is carried, the date and
/// time becomes the copy time. Declaring "can be changed" and yet silently getting the transfer
/// time only on copy is a state where the declaration and the actual behavior split, the same
/// form as pairing the timestamp declaration and implementation in #1828.
///
/// The spelling differs per provider (Drive uses the RFC 3339 of `modifiedTime`, Box uses
/// `content_modified_at`), so it only checks that **the date appears somewhere in the body**.
/// Nothing is required of a provider whose declaration is `None` — sending when there is no
/// means to reflect it would be the mistake.
///
/// **There is an arm for each of the 3 declarations.** The reason it also checks "does not carry"
/// on the side where `server_side_ops_preserve_modified_time()` is `true` is that this
/// declaration lets
/// [`RestCloudFileSystem::declared_metadata`](super::rest_cloud_filesystem::RestCloudFileSystem)
/// skip its round trip — if only the declaration is raised while an implementation that carries
/// it remains, `None` is sent as a result of the skip and the date and time disappears. The
/// omission on the caller side and the implementation on the provider side **are correct only as
/// a pair**.
async fn assert_copy_one_carries_modified_time<P: CloudProvider>(case: &RestCloudProviderCase) {
    let label = case.label;
    let provider = P::create();
    if provider.timestamp_change_support() == crate::domain::file_system::TimestampSupport::None {
        return;
    }
    let preserves = provider.server_side_ops_preserve_modified_time();

    let mut server = Server::new_async().await;
    // Set up a decoy that picks up only bodies containing the date **first**. mockito matches in
    // creation order, so a request whose body contains the date is absorbed by this. The
    // "carries" side requires the decoy to be hit and the "keeps" side requires it not to be hit
    // (`expect(0)`), measuring opposite contracts from the same single observation point.
    let mut carrying = server
        .mock("POST", case.copy_one.path)
        .match_body(Matcher::Regex(MODIFIED_DATE.to_string()))
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body);
    if preserves {
        carrying = carrying.expect(0);
    }
    let carrying = carrying.create_async().await;
    // A catcher for bodies that do not contain the date. Without it, the request on the "keeps"
    // side would fail with 501, and "did not carry it" could not be told apart from "did not send
    // at all".
    let plain = server
        .mock("POST", case.copy_one.path)
        .with_status(case.copy_one.status)
        .with_body(case.copy_one.body)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    provider
        .copy_one(
            &CloudHttp {
                client: &client,
                upload_client: &client,
                transfer_client: &client,
                base_url: &url,
                token: "dummy_token",
            },
            &case.virtual_path(COPY_SRC_ID),
            Path::new(case.write_parent_id),
            Some(COPY_NEW_NAME),
            // To a provider that declared it keeps the time, the caller passes only `None` (the
            // `declared_metadata` skips the round trip). Pass the value that follows that
            // contract here too — if it were arranged to pass `Some` and check "that it is
            // ignored", one could not tell whether the implementation merely discards the value
            // or honors the contract. In this direction the decoy also becomes a check on
            // "whether it fills in the current time or the like on its own".
            (!preserves).then(modified_time),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: copy_one with a modified time should succeed: {e:?}"));

    carrying.assert_async().await;
    if preserves {
        plain.assert_async().await;
    }
}

// ─── Helpers for the timeout tests of the cloud clients (#3184) ───────────────

/// Starts a loopback endpoint that misbehaves in time (see
/// [`crate::infrastructure::http_client::test_servers`]) on a runtime of its own, and returns the
/// runtime (keep it alive for the test's duration) with the base URL.
///
/// The file-system level API uses `block_on_async` internally, so these tests are synchronous
/// `#[test]`s, and the endpoint cannot live on a test-owned `#[tokio::test]` runtime.
pub(crate) fn serve_blocking(
    reply: crate::infrastructure::http_client::test_servers::Reply,
) -> (tokio::runtime::Runtime, String) {
    let rt = tokio::runtime::Runtime::new().expect("a runtime for the loopback endpoint");
    let url = rt.block_on(crate::infrastructure::http_client::test_servers::serve(
        reply,
    ));
    (rt, url)
}

/// Runs `f` on a helper thread and returns its result with the time it took.
///
/// A call that hangs (a client without a timeout) must fail the test instead of hanging it, so
/// the wait is guarded: when `f` has not finished within `ASYNC_RESULT_TIMEOUT` the test panics.
/// The guard is only "do not hang"; the limit under test is asserted by the caller against the
/// returned elapsed time (#1689). That tells "the guard ended the call" (a hang) apart from "the
/// client gave up by itself" (the behavior under test).
pub(crate) fn finish_within_guard<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> (T, Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let value = f();
        let _ = tx.send((value, started.elapsed()));
    });
    rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("the call hung: the client has no timeout of its own")
}
