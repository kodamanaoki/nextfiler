//! Unit tests of [`filesystem`](super) (run against a mockito mock server).
//!
//! There are three points of emphasis:
//!
//! 1. **The mapping that shows a flat key space as a hierarchy** (`CommonPrefixes` = folders, and
//!    the folder marker is not shown as content).
//! 2. **Conflict resolution.** S3 has no write that "fails if it already exists", so neglecting
//!    the prior check would corrupt an existing item without confirmation (#1153).
//! 3. **The guard on the bucket boundary.** Creating or deleting directly under the root is a
//!    bucket operation, so it is stopped with an error whose reason is clear instead of a raw API
//!    error.

use super::*;
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::infrastructure::s3_filesystem::client::S3Endpoint;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;

fn fs_for(server: &mockito::Server) -> S3FileSystem {
    let url = url::Url::parse(&server.url()).unwrap();
    let client = S3Client::new(
        S3Endpoint {
            host: url.host_str().unwrap().to_string(),
            port: url.port().unwrap(),
            secure: false,
            path_style: true,
        },
        SigningCredentials {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "us-east-1".to_string(),
        },
    )
    .unwrap();
    S3FileSystem::new(Arc::new(client), "minio.local".to_string())
}

/// A listing mock that returns "there is nothing under this prefix".
///
/// `expand_source` **always fetches the listing too, in order to detect a same-name collision
/// between an object and a folder**, so tests that target a file also need an empty listing
/// response.
fn mock_empty_listing(server: &mut mockito::Server, bucket: &str) -> mockito::Mock {
    server
        .mock("GET", format!("/{bucket}").as_str())
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create()
}

fn list(fs: &S3FileSystem, path: &str) -> Vec<FileItem> {
    let mut sink = VecSink::default();
    fs.list_directory(Path::new(path), &mut sink, None).unwrap();
    sink.items
}

/// A conflict UI that always returns the specified choice.
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

// ─── Listing ─────────────────────────────────────────────────────────

#[test]
fn test_list_root_shows_buckets_as_folders() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListAllMyBucketsResult><Buckets>\
             <Bucket><Name>zeta</Name></Bucket>\
             <Bucket><Name>alpha</Name></Bucket>\
             </Buckets></ListAllMyBucketsResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/");
    assert_eq!(items.len(), 2);
    assert!(
        items.iter().all(|i| i.is_dir()),
        "buckets are shown as folders"
    );
    // Arranged in name order (not dependent on the order S3 returns).
    assert_eq!(items[0].name, "alpha");
    assert_eq!(items[1].name, "zeta");
    // The child's path is `/bucket`.
    assert_eq!(items[0].path.to_string_lossy(), "/alpha");
}

#[test]
fn test_list_folder_maps_common_prefixes_to_folders() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Prefix>photos/</Prefix>\
             <CommonPrefixes><Prefix>photos/2026/</Prefix></CommonPrefixes>\
             <Contents><Key>photos/a.jpg</Key><Size>10</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/b/photos");
    assert_eq!(items.len(), 2);
    // Folders first.
    assert_eq!(items[0].name, "2026");
    assert!(items[0].is_dir());
    assert_eq!(items[0].path.to_string_lossy(), "/b/photos/2026");
    assert_eq!(items[1].name, "a.jpg");
    assert!(!items[1].is_dir());
    assert_eq!(items[1].size, 10);
}

/// **The folder marker is not shown as content.** If shown, the folder itself would line up as a
/// child every time it is opened, and one could descend endlessly.
#[test]
fn test_list_hides_the_folder_marker_object() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Prefix>photos/</Prefix>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>10</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let items = list(&fs, "/b/photos");
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["a.jpg"],
        "the folder marker is not shown as content"
    );
}

/// The listing returns everything across pages (it goes to fetch the continuation of
/// `IsTruncated`).
#[test]
fn test_list_follows_continuation_token() {
    let mut server = mockito::Server::new();
    let _page1 = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Missing)
        .with_status(200)
        .create();
    let _first = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "list-type".into(),
            "2".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>true</IsTruncated>\
             <NextContinuationToken>T2</NextContinuationToken>\
             <Contents><Key>a.txt</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let _second = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "continuation-token".into(),
            "T2".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>b.txt</Key><Size>2</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let names: Vec<String> = list(&fs, "/b").into_iter().map(|i| i.name).collect();
    assert!(
        names.contains(&"a.txt".to_string()),
        "first page: {names:?}"
    );
    assert!(
        names.contains(&"b.txt".to_string()),
        "second page: {names:?}"
    );
}

// ─── get_item ────────────────────────────────────────────────────────

#[test]
fn test_get_item_file() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "42")
        .create();

    let fs = fs_for(&server);
    let item = fs.get_item(Path::new("/b/a.txt")).unwrap();
    assert_eq!(item.name, "a.txt");
    assert!(!item.is_dir());
    assert_eq!(item.size, 42);
}

/// An **implicit folder** without a marker can also be resolved as a folder.
#[test]
fn test_get_item_implicit_folder() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "photos/".into(),
        )]))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();

    let fs = fs_for(&server);
    let item = fs.get_item(Path::new("/b/photos")).unwrap();
    assert!(item.is_dir(), "it is a folder if there are keys below it");
    assert_eq!(item.name, "photos");
}

#[test]
fn test_get_item_missing_is_path_not_found() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/nope").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();

    let fs = fs_for(&server);
    let err = fs.get_item(Path::new("/b/nope")).unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    assert!(!fs.exists(Path::new("/b/nope")));
}

/// `try_exists` maps a 404 of `HeadObject` (→ "does not exist" is settled by an empty listing) to
/// `Ok(false)` (#2139).
#[test]
fn test_try_exists_reports_404_as_false() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/nope").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();

    let fs = fs_for(&server);
    assert!(!fs.try_exists(Path::new("/b/nope")).unwrap());
}

/// A permission, communication or signature failure is not collapsed into "does not exist"
/// (#2139). If `dest_exists` read it as "does not exist" it would go on to an unconfirmed
/// overwrite, so the test also checks that it is not `PathNotFound`.
#[test]
fn test_try_exists_propagates_403_and_exists_folds_it() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/secret").with_status(403).create();

    let fs = fs_for(&server);
    let err = fs.try_exists(Path::new("/b/secret")).unwrap_err();
    assert!(!matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    assert!(!fs.exists(Path::new("/b/secret")));
}

// ─── Creation ────────────────────────────────────────────────────────

/// Creating a folder puts a 0-byte marker named `key/`.
///
/// **It also passes when the parent is the bucket itself (the key is empty)** (#1855). When the
/// full path was received, it was rejected by hard-coding `S3Location::Object`, and now that the
/// parent is received, copying that check would wrongly refuse creation directly under a bucket.
/// The check is the same "is there a bucket" as `create_file`.
#[test]
fn test_create_dir_puts_a_marker_object() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b"), "photos", None)
        .unwrap();
    // What is returned is the ordinary path without a trailing `/` (it becomes the parent to which
    // children are joined).
    assert_eq!(created.to_string_lossy(), "/b/photos");
    put.assert();
}

/// When creating under an existing key, the name is appended to the parent's key (#1855).
///
/// An implementation that drops the parent's key would make the marker `2026/` and have it appear
/// directly under the bucket, so looking at the URL of the `PUT` always makes it fail.
#[test]
fn test_create_dir_under_a_key_appends_to_the_parent_key() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/2026/")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b/photos"), "2026", None)
        .unwrap();
    assert_eq!(created.to_string_lossy(), "/b/photos/2026");
    put.assert();
}

/// If the name is empty, **nothing is PUT** (#1871).
///
/// The gate is the single one on the [`WritableFileSystem::create_dir`] side, but it is measured
/// on S3 because **the damage of a pass-through is silent only here**. `join_key("", "")` becomes
/// an empty key, and the marker is `/` = **an object named `/` is actually put**. Before the kind
/// of error, "zero round trips" is pinned.
#[test]
fn test_create_dir_with_an_empty_name_puts_nothing_at_the_bucket_root() {
    let mut server = mockito::Server::new();
    let never = server.mock("PUT", mockito::Matcher::Any).expect(0).create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b"), "", None)
        .unwrap_err();
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "must be returned as InvalidPath: {err:?}"
    );
    never.assert();
}

/// The same under a key (#1871). With a pass-through the marker would be `photos/` = **the
/// parent's own key**, and success would be reported although nothing is added.
#[test]
fn test_create_dir_with_an_empty_name_does_not_rewrite_the_parent_marker() {
    let mut server = mockito::Server::new();
    let never = server.mock("PUT", mockito::Matcher::Any).expect(0).create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/b/photos"), "", None)
        .unwrap_err();
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "must be returned as InvalidPath: {err:?}"
    );
    never.assert();
}

#[test]
fn test_create_file_puts_an_empty_object() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/photos/New%20File.txt")
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let created = fs
        .as_writable()
        .unwrap()
        .create_file(Path::new("/b/photos"), "New File.txt", None)
        .unwrap();
    assert_eq!(created.to_string_lossy(), "/b/photos/New File.txt");
    put.assert();
}

// ─── Guard on the bucket boundary ────────────────────────────────────

/// Creating a folder directly under the root is **creating a bucket**, so it is stopped with an
/// error whose reason is clear.
#[test]
fn test_create_dir_at_root_is_rejected_with_a_reason() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .create_dir(Path::new("/"), "new-bucket", None)
        .unwrap_err();
    assert!(err.to_string().contains("bucket"), "got {err}");
}

/// Deleting a bucket itself is stopped in the same way (so a mistaken operation does not remove a
/// bucket).
#[test]
fn test_delete_bucket_is_rejected_with_a_reason() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/my-bucket")], None, None, None, None)
        .unwrap_err();
    assert!(err.to_string().contains("bucket"), "got {err}");
}

// ─── Deletion ────────────────────────────────────────────────────────

#[test]
fn test_delete_file_sends_one_delete() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let delete = server
        .mock("DELETE", "/b/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    fs.as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/a.txt")], None, None, None, None)
        .unwrap();
    delete.assert();
}

/// **Deleting a folder deletes the keys below it one by one** (S3 has no recursive deletion).
#[test]
fn test_delete_folder_removes_every_key_under_the_prefix() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             <Contents><Key>photos/2026/b.jpg</Key><Size>2</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    // The marker (`photos/`) is included in the prefix listing, so it is DELETEd **only once**. If
    // it were also deleted separately from the listing, two DELETEs would go to the same key (the
    // implementation originally did so).
    let d_marker = server
        .mock("DELETE", "/b/photos/")
        .with_status(204)
        .expect(1)
        .create();
    let d_a = server
        .mock("DELETE", "/b/photos/a.jpg")
        .with_status(204)
        .expect(1)
        .create();
    let d_b = server
        .mock("DELETE", "/b/photos/2026/b.jpg")
        .with_status(204)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    fs.as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/photos")], None, None, None, None)
        .unwrap();

    d_a.assert();
    d_b.assert();
    d_marker.assert();
}

/// Deletion does not go through a trash → no `TrashedItem` is returned (not an Undo target).
#[test]
fn test_delete_reports_no_trashed_items() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _delete = server.mock("DELETE", "/b/a.txt").with_status(204).create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let trashed = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/a.txt")], None, None, None, None)
        .unwrap();
    assert!(trashed.is_empty());
    assert!(fs.as_writable().unwrap().supports_permanent_delete());
}

/// S3 deletion is permanent and there is no trash, so it is a target of the Virtual Trash
/// (#1434).
#[test]
fn test_supports_virtual_trash() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    assert!(
        fs.as_writable()
            .unwrap()
            .supports_virtual_trash(&PathBuf::from("/b/a.txt"))
    );
}

// ─── remove_empty_dir (#2029) ────────────────────────────────────────

/// If what is below is only the marker itself (i.e. an empty folder), only the marker is
/// `DELETE`d and the result is `Removed`.
#[test]
fn test_remove_empty_dir_deletes_only_the_marker() {
    let mut server = mockito::Server::new();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server
        .mock("DELETE", "/b/photos/")
        .with_status(204)
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let outcome = fs
        .as_writable()
        .unwrap()
        .remove_empty_dir(Path::new("/b/photos"))
        .expect("an empty folder must be removable");
    assert_eq!(
        outcome,
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    delete.assert();
}

/// If there is a key other than the marker below, it returns `Err` and sends no `DELETE`.
#[test]
fn test_remove_empty_dir_refuses_a_prefix_with_children() {
    let mut server = mockito::Server::new();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/</Key><Size>0</Size></Contents>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server.mock("DELETE", "/b/photos/").expect(0).create();

    let fs = fs_for(&server);
    let result = fs
        .as_writable()
        .unwrap()
        .remove_empty_dir(Path::new("/b/photos"));
    assert!(result.is_err(), "a non-empty folder must not be removable");
    delete.assert();
}

// ─── Conflict resolution ─────────────────────────────────────────────

/// If there is no item of the same name at the destination, it copies without asking.
#[test]
fn test_copy_without_conflict_does_not_ask() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // The destination does not exist (HEAD 404 → the listing is also empty).
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(404)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// The destination name of a flatten copy / flatten move (#1479) **appears with the same spelling
/// in both the key of the existence check and the key of `CopyObject`**.
///
/// S3's `CopyObject` **overwrites unconditionally**, so if the key that is checked and the key that
/// is actually written diverge, it cannot be undone — checking with the source's name and writing
/// with the folded name would corrupt an existing item without confirmation, and the reverse
/// would check with the folded name and write with the source's name, so the very collision this
/// feature is meant to prevent would occur as it is.
#[test]
fn test_copy_probes_and_writes_the_given_dest_name() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // **Check with the folded name.** An implementation that checks with the source's name
    // (`a.txt`) would leave this mock hit 0 times.
    let probe = server
        .mock("HEAD", "/b/dst/2024_a.txt")
        .with_status(404)
        .expect(1)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/2024_a.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            Some(&[Some("2024_a.txt".to_string())]),
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    probe.assert();
    copy.assert();
}

/// **If the destination exists, it always asks.** If `Skip` is chosen, not a single copy is sent
/// (S3's `CopyObject` overwrites unconditionally, so the existing item is gone the moment it is
/// sent).
#[test]
fn test_copy_conflict_skip_does_not_touch_the_destination() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(0)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// If `Overwrite` is chosen, it overwrites as it is.
#[test]
fn test_copy_conflict_overwrite_copies_over() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

/// `Cancel` stops the whole transfer.
#[test]
fn test_copy_conflict_cancel_stops_the_operation() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
}

/// #2066: Duplication also looks at the cancel flag. If the flag is raised, it ends with
/// `OperationCancelled` and **duplicates not a single key** (0 PUTs of `CopyObject`).
///
/// The flag is raised before being passed in, so even though the expansion (HEAD / listing)
/// finishes, it stops at the head of the copy loop. An implementation that has not wired the flag
/// into `duplicate_item` would issue one PUT and return `Ok`.
#[test]
fn test_duplicate_stops_when_the_cancel_flag_is_raised() {
    use std::sync::atomic::AtomicBool;

    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    // The destination does not exist (HEAD 404 → the listing is also empty).
    let _dest_head = server.mock("HEAD", "/b/a~1.txt").with_status(404).create();
    let _empty = mock_empty_listing(&mut server, "b");
    let copy = server
        .mock("PUT", "/b/a~1.txt")
        .match_header("x-amz-copy-source", "/b/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let cancel = AtomicBool::new(true);
    let (made, res) = fs.as_writable().unwrap().duplicate_item(
        Path::new("/b/a.txt"),
        Path::new("/b"),
        "a~1.txt",
        None,
        Some(&cancel),
    );
    let err = res.unwrap_err();
    assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
    assert_eq!(
        made, None,
        "nothing was carried over, so nothing was created"
    );
    copy.assert();
}

// ─── Coexistence of an object and a prefix of the same name ──────────

/// **In S3, an object `foo` and `foo/bar.txt` can coexist.**
///
/// Listing the parent shows both the file `foo` and the folder `foo`, but the FS boundary path is
/// `/b/foo` for both and they cannot be told apart. If they were collapsed by "prefer the
/// object", **the file would be deleted when the user thought they were deleting the folder**. It
/// must stop at the entry point of the destructive operation.
#[test]
fn test_object_colliding_with_a_prefix_is_rejected_instead_of_guessing() {
    let mut server = mockito::Server::new();
    // `foo` exists as an object.
    let _head = server
        .mock("HEAD", "/b/foo")
        .with_status(200)
        .with_header("Content-Length", "3")
        .create();
    // At the same time there is also a key under `foo/`.
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>foo/bar.txt</Key><Size>7</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    // Neither of the actual items may be touched.
    let delete_object = server
        .mock("DELETE", "/b/foo")
        .with_status(204)
        .expect(0)
        .create();
    let delete_child = server
        .mock("DELETE", "/b/foo/bar.txt")
        .with_status(204)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let err = fs
        .as_writable()
        .unwrap()
        .delete_items(&[PathBuf::from("/b/foo")], None, None, None, None)
        .unwrap_err();
    let ambiguous = ErrorDetail::key("error-detail-s3-object-and-prefix").to_string();
    assert!(
        err.to_string().contains(&ambiguous),
        "the text must convey that it is ambiguous: {err}"
    );

    delete_object.assert();
    delete_child.assert();
}

/// A location argument naming an object that shares its name with a prefix opens the folder
/// (#3147, PR#3157 review): `location_item` answers "directory" while `get_item` keeps preferring
/// the object. Contrast: an object with nothing under `{key}/` stays a file.
///
/// Fails when: `location_item` returns the object as `get_item` does — `nextfiler.exe
/// s3://…/b/foo` then redirects to `/b`, and the contents of `foo/` cannot be opened by argument.
#[test]
fn test_location_item_answers_folder_when_an_object_shares_a_prefix() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/foo")
        .with_status(200)
        .with_header("Content-Length", "3")
        .create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::UrlEncoded("prefix".into(), "foo/".into()))
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>foo/bar.txt</Key><Size>7</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let _head_plain = server
        .mock("HEAD", "/b/plain.txt")
        .with_status(200)
        .with_header("Content-Length", "3")
        .create();
    let _list_plain = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "plain.txt/".into(),
        ))
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let fs = fs_for(&server);

    let shared = fs.location_item(Path::new("/b/foo")).unwrap();
    assert_eq!(shared.file_type, FileType::Directory);
    assert_eq!(
        fs.get_item(Path::new("/b/foo")).unwrap().file_type,
        FileType::File,
        "get_item keeps preferring the object"
    );
    let plain = fs.location_item(Path::new("/b/plain.txt")).unwrap();
    assert_eq!(plain.file_type, FileType::File);
}

/// A denied listing under `{key}/` keeps the object's answer (#3147, PR#3157 review): a policy can
/// allow `HeadObject` and the parent's listing while denying `prefix={key}/` (`s3:prefix`).
///
/// Fails when: the denial is returned — the launch argument then lists the object as a folder,
/// which the same policy denies, instead of opening the readable parent with the file selected.
#[test]
fn test_location_item_keeps_the_object_when_the_prefix_listing_is_denied() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/dir/report.txt")
        .with_status(200)
        .with_header("Content-Length", "3")
        .create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "dir/report.txt/".into(),
        ))
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>nope</Message></Error>")
        .create();
    let fs = fs_for(&server);

    let item = fs.location_item(Path::new("/b/dir/report.txt")).unwrap();

    assert_eq!(item.file_type, FileType::File);
}

// ─── Do not crush an error of the existence check ────────────────────

/// **Do not crush "could not be confirmed" into "does not exist".**
///
/// If a check of the destination failed with a 403 and was read as "does not exist", S3's
/// unconditional `CopyObject` would corrupt the existing destination without confirmation. The
/// transfer itself must be stopped.
#[test]
fn test_destination_probe_failure_stops_the_transfer() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _src_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::UrlEncoded(
            "prefix".into(),
            "a.txt/".into(),
        ))
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    // The check of the destination fails with a permission error.
    let _dest_head = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(403)
        .create();
    let _dest_list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>nope</Message></Error>")
        .create();
    let copy = server
        .mock("PUT", "/b/dst/a.txt")
        .with_status(200)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/b/a.txt")],
            None,
            None,
            Path::new("/b/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    assert!(
        matches!(err, AppError::PermissionDenied(_)),
        "the reason it could not be confirmed must come out as it is: {err:?}"
    );

    copy.assert();
}

// ─── Transfer onto itself or into its own subtree ────────────────────

/// **Moving to the same place loses the actual item.** A move is "copy, then delete", so if the
/// destination is the same key as the source it would copy itself and then delete (#1153 had the
/// same type of data loss in the flat-id kinds). It is stopped in the FS too, without relying on
/// the UI side's no-op guard.
#[test]
fn test_move_onto_itself_is_rejected_before_deleting() {
    let mut server = mockito::Server::new();
    let _head = server
        .mock("HEAD", "/b/dir/a.txt")
        .with_status(200)
        .with_header("Content-Length", "5")
        .create();
    // Neither the copy nor the deletion **may be sent**.
    let copy = server
        .mock("PUT", "/b/dir/a.txt")
        .with_status(200)
        .expect(0)
        .create();
    let delete = server
        .mock("DELETE", "/b/dir/a.txt")
        .with_status(204)
        .expect(0)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .move_items(
            &[PathBuf::from("/b/dir/a.txt")],
            None,
            None,
            Path::new("/b/dir"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    let onto_itself = ErrorDetail::key("error-detail-copy-onto-itself").to_string();
    assert!(err.to_string().contains(&onto_itself), "got {err}");

    copy.assert();
    delete.assert();
}

/// Moving a folder into its own subtree creates a copy outside the key list gathered earlier and
/// then deletes the original, breaking the tree. It is stopped before anything is sent.
#[test]
fn test_move_a_folder_into_its_own_descendant_is_rejected() {
    let mut server = mockito::Server::new();
    let _head = server.mock("HEAD", "/b/photos").with_status(404).create();
    let _list = server
        .mock("GET", "/b")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            "<ListBucketResult><IsTruncated>false</IsTruncated>\
             <Contents><Key>photos/a.jpg</Key><Size>1</Size></Contents>\
             </ListBucketResult>",
        )
        .create();
    let delete = server
        .mock("DELETE", "/b/photos/a.jpg")
        .with_status(204)
        .expect(0)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let err = fs
        .as_writable()
        .unwrap()
        .move_items(
            &[PathBuf::from("/b/photos")],
            None,
            None,
            Path::new("/b/photos/2026"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_err();
    let into_itself = ErrorDetail::key("error-detail-copy-into-itself").to_string();
    assert!(err.to_string().contains(&into_itself), "got {err}");

    delete.assert();
}

/// A key of the same name in another bucket is **not itself**, so it passes (the guard is not
/// applied too strongly).
#[test]
fn test_same_key_in_another_bucket_is_not_self() {
    let mut server = mockito::Server::new();
    let _src_head = server
        .mock("HEAD", "/src/dir/a.txt")
        .with_status(200)
        .with_header("Content-Length", "5")
        .create();
    let _dest_head = server
        .mock("HEAD", "/dst/dir/a.txt")
        .with_status(404)
        .create();
    let _dest_list = server
        .mock("GET", "/dst")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
        .create();
    let copy = server
        .mock("PUT", "/dst/dir/a.txt")
        .match_header("x-amz-copy-source", "/src/dir/a.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();
    let _empty = mock_empty_listing(&mut server, "src");

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable()
        .unwrap()
        .copy_items(
            &[PathBuf::from("/src/dir/a.txt")],
            None,
            None,
            Path::new("/dst/dir"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    copy.assert();
}

// ─── Reading and writing ─────────────────────────────────────────────

#[test]
fn test_open_read_on_a_bucket_is_rejected() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    assert!(fs.open_read(Path::new("/b")).is_err());
    assert!(fs.open_read(Path::new("/")).is_err());
}

#[test]
fn test_name_equivalence_is_exact() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    // S3 keys are case-sensitive. Folding them coarsely would read different items as colliding
    // (#1162).
    assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
}

#[test]
fn test_timestamps_cannot_be_set() {
    let server = mockito::Server::new();
    let fs = fs_for(&server);
    let writable = fs.as_writable().unwrap();
    assert_eq!(writable.timestamp_change_support(), TimestampSupport::None);
    assert!(
        writable
            .update_timestamps(Path::new("/b/a.txt"), None, None, None, None)
            .is_err()
    );
}

/// The material for "unverified" in the post-copy verification (#1387) is **only the items that
/// were actually sent**. If even the items skipped by a conflict were included, something that was
/// not carried over would become a problem row.
///
/// It fails under a mutation that includes all the items (`a.txt` would appear in `server_copied`
/// even if skipped).
#[test]
fn copied_items_exclude_skipped_conflicts() {
    let mut server = mockito::Server::new();
    // a.txt is at the destination = skipped. b.txt is not = sent.
    let _a_src = server
        .mock("HEAD", "/b/a.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _a_dest = server
        .mock("HEAD", "/b/dst/a.txt")
        .with_status(200)
        .with_header("Content-Length", "9")
        .create();
    let _b_src = server
        .mock("HEAD", "/b/b.txt")
        .with_status(200)
        .with_header("Content-Length", "1")
        .create();
    let _b_dest = server
        .mock("HEAD", "/b/dst/b.txt")
        .with_status(404)
        .create();
    let _empty = mock_empty_listing(&mut server, "b");
    let copy = server
        .mock("PUT", "/b/dst/b.txt")
        .match_header("x-amz-copy-source", "/b/b.txt")
        .with_status(200)
        .with_body("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>")
        .expect(1)
        .create();

    let fs = fs_for(&server);
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcome, res) = fs.as_writable().unwrap().copy_items_partial(
        &[PathBuf::from("/b/a.txt"), PathBuf::from("/b/b.txt")],
        None,
        None,
        Path::new("/b/dst"),
        None,
        &mut conflict,
        None,
        None,
        true,
    );

    assert!(res.is_ok(), "{res:?}");
    copy.assert();
    assert_eq!(outcome.server_copied, Some(vec![PathBuf::from("/b/b.txt")]));
}

/// #2627: `create_file` is a conditional PUT (`If-None-Match: *`), so it declares exclusive
/// creation.
#[tokio::test]
async fn s3_declares_exclusive_create() {
    let server = mockito::Server::new_async().await;
    let fs = fs_for(&server);
    assert!(fs.supports_exclusive_create());
}

/// Passing `item_location` through `s3_filesystem::endpoint_profile` matches the identity
/// (host / port / access key ID / secure) with which the client was created. It is the same as
/// the key that `S3SchemeProvider::resolve` looks up. Both https and http.
#[test]
fn item_location_matches_resolver_identity() {
    use crate::infrastructure::s3_filesystem::endpoint_profile;
    for secure in [false, true] {
        let client = S3Client::new(
            S3Endpoint {
                host: "s3.example.com".to_string(),
                port: 9000,
                secure,
                path_style: true,
            },
            SigningCredentials {
                access_key_id: "AKIAEXAMPLE".to_string(),
                secret_access_key: "secret".to_string(),
                region: "us-east-1".to_string(),
            },
        )
        .unwrap();
        let fs = S3FileSystem::new(Arc::new(client), "label".to_string());
        let loc = fs.item_location(Path::new("/bucket/dir/a.txt")).unwrap();
        let VirtualPath::S3 {
            host,
            port,
            user,
            path,
            secure: loc_secure,
        } = loc
        else {
            panic!("S3 must be VirtualPath::S3");
        };
        assert_eq!(
            endpoint_profile(&host, port, &user, loc_secure),
            endpoint_profile("s3.example.com", 9000, "AKIAEXAMPLE", secure)
        );
        assert_eq!(path, "/bucket/dir/a.txt");
    }
}
