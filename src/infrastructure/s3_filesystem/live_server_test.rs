//! Live verification against a real S3 / S3-compatible server (#407, `#[ignore]`, not covered by
//! CI).
//!
//! A mock server (mockito) returns only **the responses we decided on**, so it cannot tell whether
//! the signature is accepted by a real server, whether the real XML can be interpreted, or whether
//! the folder mapping holds in the actual key space. This verifies end-to-end against a real
//! server.
//!
//! # The connection target is given by environment variables
//!
//! The same policy as WebDAV (#870). There is no public S3 that can be read and written (AWS
//! needs an account and billing), so point it at a local MinIO or the like:
//!
//! ```text
//! set NEXTFILER_S3_HOST=127.0.0.1
//! set NEXTFILER_S3_PORT=9000
//! set NEXTFILER_S3_PLAIN=1                 # when given, s3http:// (plain HTTP)
//! set NEXTFILER_S3_KEY=nextfiler
//! set NEXTFILER_S3_SECRET=nextfiler-407
//! set NEXTFILER_S3_REGION=us-east-1        # optional (default us-east-1)
//! set NEXTFILER_S3_BUCKET=nextfiler-test   # the bucket to write to
//! cargo test --lib s3_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! If the environment variables are not set, **a test exits successfully without verifying
//! anything** (so that running the whole thing with `--ignored` does not fail on the machine of a
//! developer who has not set them). The write tests touch only what is under `nextfiler-live-<pid>/`
//! and delete it at the end.
//!
//! # Verified servers
//!
//! | Server | Configuration | Result |
//! |---|---|---|
//! | MinIO (`quay.io/minio/minio:latest`) | plain HTTP, path-style (`s3http://127.0.0.1:9000`) | all the tests below pass (2026-08-08) |

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::s3_filesystem::client::{S3Client, S3Endpoint};
use crate::infrastructure::s3_filesystem::connections::S3Connections;
use crate::infrastructure::s3_filesystem::filesystem::S3FileSystem;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The connection settings read from environment variables.
struct LiveConfig {
    host: String,
    port: u16,
    secure: bool,
    access_key_id: String,
    secret_access_key: String,
    region: String,
    bucket: String,
}

impl LiveConfig {
    /// Reads from environment variables. `None` if a required item is missing (the test is
    /// skipped).
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_S3_HOST").ok()?;
        let access_key_id = std::env::var("NEXTFILER_S3_KEY").ok()?;
        let secret_access_key = std::env::var("NEXTFILER_S3_SECRET").ok()?;
        let bucket = std::env::var("NEXTFILER_S3_BUCKET").ok()?;
        let secure = std::env::var("NEXTFILER_S3_PLAIN").is_err();
        let port = std::env::var("NEXTFILER_S3_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| S3Endpoint::default_port(secure));
        let region =
            std::env::var("NEXTFILER_S3_REGION").unwrap_or_else(|_| "us-east-1".to_string());
        Some(Self {
            host,
            port,
            secure,
            access_key_id,
            secret_access_key,
            region,
            bucket,
        })
    }

    fn credential(&self) -> Credential {
        Credential::AccessKey {
            access_key_id: self.access_key_id.clone(),
            secret_access_key: self.secret_access_key.clone(),
            region: self.region.clone(),
        }
    }

    fn filesystem(&self) -> S3FileSystem {
        let endpoint = S3Endpoint {
            host: self.host.clone(),
            port: self.port,
            secure: self.secure,
            path_style: S3Endpoint::default_path_style(&self.host),
        };
        let client = S3Client::new(
            endpoint,
            SigningCredentials {
                access_key_id: self.access_key_id.clone(),
                secret_access_key: self.secret_access_key.clone(),
                region: self.region.clone(),
            },
        )
        .expect("failed to build the S3 client");
        S3FileSystem::new(Arc::new(client), format!("{}:{}", self.host, self.port))
    }

    /// The work folder dedicated to this test run (`/bucket/nextfiler-live-<pid>`).
    fn work_dir(&self) -> PathBuf {
        PathBuf::from(format!(
            "/{}/nextfiler-live-{}",
            self.bucket,
            std::process::id()
        ))
    }
}

/// If the environment variables are absent, returns `None` and the caller skips.
macro_rules! live_or_skip {
    () => {
        match LiveConfig::from_env() {
            Some(config) => config,
            None => {
                eprintln!("skipping because NEXTFILER_S3_* is not set");
                return;
            }
        }
    };
}

/// A conflict UI that always returns the specified choice.
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

/// Splits a full path into `(parent, name)` and calls [`WritableFileSystem::create_dir`] (#1855).
///
/// S3 is path-based, so it is easier to read if a test can write "the place to create" as a full
/// path. The splitting is done in this one place, and even a location directly under the root such
/// as `/should-not-be-created` is passed with `/` as the parent (so the check for rejection
/// holds).
fn mkdir(writable: &dyn WritableFileSystem, path: &Path) -> Result<PathBuf, AppError> {
    let parent = path.parent().expect("a path that has a parent");
    let name = path
        .file_name()
        .expect("a path that has a name")
        .to_string_lossy();
    writable.create_dir(parent, &name, None)
}

fn write_file(fs: &S3FileSystem, path: &Path, body: &[u8]) {
    let writable = fs.as_writable().expect("S3 is writable");
    let mut writer = writable
        .open_write(path, Some(body.len() as u64), None, None)
        .expect("open_write");
    writer.write_all(body).expect("write_all");
    writer.flush().expect("flush");
}

fn read_file(fs: &S3FileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn names(fs: &S3FileSystem, dir: &Path) -> Vec<String> {
    collect_directory(fs, dir)
        .expect("list_directory")
        .into_iter()
        .map(|i| i.name)
        .collect()
}

/// Deletes the whole work folder (cleanup).
fn cleanup(fs: &S3FileSystem, work: &Path) {
    if let Some(writable) = fs.as_writable() {
        let _ = writable.delete_items(&[work.to_path_buf()], None, None, None, None);
    }
}

// ─── Reading ─────────────────────────────────────────────────────────

/// The bucket list (the root) can be obtained. The first gate for **the signature being accepted
/// by a real server**.
#[test]
#[ignore]
fn live_lists_buckets_at_the_root() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let buckets = names(&fs, Path::new("/"));
    assert!(
        buckets.contains(&config.bucket),
        "the bucket to write to must appear in the list: {buckets:?}"
    );
}

/// `CommonPrefixes` appear as folders and `Contents` as files.
#[test]
#[ignore]
fn live_lists_a_bucket_as_a_hierarchy() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let items =
        collect_directory(&fs, Path::new(&format!("/{}", config.bucket))).expect("list_directory");
    // Folders first, then files (the order arranged on the client side).
    let first_file = items.iter().position(|i| !i.is_dir());
    if let Some(pos) = first_file {
        assert!(
            items[pos..].iter().all(|i| !i.is_dir()),
            "folders must line up first: {:?}",
            items
                .iter()
                .map(|i| (&i.name, i.is_dir()))
                .collect::<Vec<_>>()
        );
    }
}

// ─── Writing and round trips ─────────────────────────────────────────

/// One full cycle of create → upload → download → delete.
#[test]
#[ignore]
fn live_round_trip_upload_and_download() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");

    mkdir(writable, &work).expect("create_dir");
    // It can be resolved as a folder (via the marker).
    assert!(fs.get_item(&work).expect("get_item").is_dir());

    let file = work.join("hello.txt");
    write_file(&fs, &file, b"live round trip");
    assert_eq!(read_file(&fs, &file), b"live round trip");
    assert_eq!(fs.get_item(&file).expect("get_item").size, 15);

    // It appears in the listing (the marker is not shown as content).
    let listed = names(&fs, &work);
    assert_eq!(
        listed,
        vec!["hello.txt"],
        "the marker must not get mixed in"
    );

    cleanup(&fs, &work);
    assert!(!fs.exists(&file), "it does not exist after deletion");
}

/// **The object is created even for a 0-byte file** (preventing the same type of silent failure
/// as #1080).
#[test]
#[ignore]
fn live_zero_byte_file_is_created() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let empty = work.join("empty.bin");
    write_file(&fs, &empty, b"");
    assert!(
        fs.exists(&empty),
        "the object must be created even for 0 bytes"
    );
    assert_eq!(fs.get_item(&empty).expect("get_item").size, 0);
    assert_eq!(read_file(&fs, &empty), b"");

    cleanup(&fs, &work);
}

/// A **multipart upload** completes on a real server.
///
/// Writing a body larger than the part size (8 MiB) enters the route `CreateMultipartUpload` →
/// `UploadPart`×n → `CompleteMultipartUpload`. It also verifies that it passes even when the
/// final part is under 5 MiB (S3's constraint "at least 5 MiB except for the last part").
#[test]
#[ignore]
fn live_multipart_upload_completes() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    // Over 8 MiB = 2 parts or more. The final part is 1 MiB.
    let size = 9 * 1024 * 1024;
    let body: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let big = work.join("big.bin");
    write_file(&fs, &big, &body);

    assert_eq!(
        fs.get_item(&big).expect("get_item").size,
        size as u64,
        "the total length sent by multipart must match"
    );
    let downloaded = read_file(&fs, &big);
    assert_eq!(downloaded.len(), body.len());
    assert!(downloaded == body, "the contents must match byte for byte");

    cleanup(&fs, &work);
}

/// A key containing non-ASCII characters and symbols round-trips (a check that the canonical URI
/// of the signature and the URL match).
///
/// `&` is returned as an entity reference in the response XML, so this also looks at **how the
/// parsing side handles entity references**.
#[test]
#[ignore]
fn live_special_characters_in_keys_round_trip() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tricky = [
        "a & b.txt",
        "資料 メモ.txt",
        "plus+sign.txt",
        "100% done.txt",
    ];
    for name in tricky {
        write_file(&fs, &work.join(name), name.as_bytes());
    }

    let mut listed = names(&fs, &work);
    listed.sort();
    let mut expected: Vec<String> = tricky.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        listed, expected,
        "keys with symbols and non-ASCII characters must be restored in the listing"
    );

    for name in tricky {
        assert_eq!(read_file(&fs, &work.join(name)), name.as_bytes());
    }

    cleanup(&fs, &work);
}

// ─── Server-side transfer and conflict resolution ────────────────────

/// A copy by the server-side `CopyObject`, and that it **asks for confirmation on a conflict**.
#[test]
#[ignore]
fn live_copy_resolves_conflicts() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let src_dir = work.join("src");
    let dst_dir = work.join("dst");
    mkdir(writable, &src_dir).expect("create_dir src");
    mkdir(writable, &dst_dir).expect("create_dir dst");
    write_file(&fs, &src_dir.join("a.txt"), b"source");

    // No conflict: it is copied as it is.
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items");
    assert_eq!(read_file(&fs, &dst_dir.join("a.txt")), b"source");

    // Conflict + Skip: the existing item is kept (S3's CopyObject overwrites unconditionally, so
    // getting this wrong would break it silently).
    write_file(&fs, &dst_dir.join("a.txt"), b"existing");
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items (skip)");
    assert_eq!(
        read_file(&fs, &dst_dir.join("a.txt")),
        b"existing",
        "choosing Skip must keep the existing item"
    );

    // Conflict + Overwrite: it is overwritten.
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items (overwrite)");
    assert_eq!(read_file(&fs, &dst_dir.join("a.txt")), b"source");

    cleanup(&fs, &work);
}

/// Moving a folder (copy + delete) holds together with everything below it.
#[test]
#[ignore]
fn live_moves_a_folder_with_its_contents() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tree = work.join("tree");
    let nested = tree.join("nested");
    mkdir(writable, &tree).expect("create_dir tree");
    mkdir(writable, &nested).expect("create_dir nested");
    write_file(&fs, &tree.join("top.txt"), b"top");
    write_file(&fs, &nested.join("deep.txt"), b"deep");

    let dest = work.join("moved");
    mkdir(writable, &dest).expect("create_dir dest");

    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .move_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("move_items");

    assert!(!fs.exists(&tree), "the move source must be gone");
    assert_eq!(read_file(&fs, &dest.join("tree").join("top.txt")), b"top");
    assert_eq!(
        read_file(&fs, &dest.join("tree").join("nested").join("deep.txt")),
        b"deep",
        "nested items must also move while keeping their relative keys"
    );

    cleanup(&fs, &work);
}

/// A rename (copy + delete within the same parent).
#[test]
#[ignore]
fn live_renames_a_file() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let before = work.join("before.txt");
    write_file(&fs, &before, b"renamed");
    writable.rename(&before, "after.txt", None).expect("rename");

    assert!(!fs.exists(&before));
    assert_eq!(read_file(&fs, &work.join("after.txt")), b"renamed");

    cleanup(&fs, &work);
}

/// Recursive deletion of a folder (S3 has no recursive deletion, so the keys below are deleted
/// one by one).
#[test]
#[ignore]
fn live_deletes_a_folder_recursively() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tree = work.join("to-delete");
    mkdir(writable, &tree).expect("create_dir");
    write_file(&fs, &tree.join("a.txt"), b"a");
    write_file(&fs, &tree.join("sub").join("b.txt"), b"b");

    writable
        .delete_items(std::slice::from_ref(&tree), None, None, None, None)
        .expect("delete_items");
    assert!(!fs.exists(&tree), "the whole folder must be gone");
    assert!(
        !fs.exists(&tree.join("sub").join("b.txt")),
        "what is below must also be gone"
    );

    cleanup(&fs, &work);
}

/// **Creating or deleting a bucket is stopped with an error whose reason is clear** (so a mistaken
/// operation does not remove a bucket).
#[test]
#[ignore]
fn live_bucket_level_operations_are_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let writable = fs.as_writable().expect("S3 is writable");

    let err = mkdir(writable, Path::new("/should-not-be-created"))
        .expect_err("creation directly under the root is stopped");
    assert!(err.to_string().contains("bucket"), "got {err}");

    let err = writable
        .delete_items(
            &[PathBuf::from(format!("/{}", config.bucket))],
            None,
            None,
            None,
            None,
        )
        .expect_err("deleting a bucket is stopped");
    assert!(err.to_string().contains("bucket"), "got {err}");
}

// ─── Preparation for GUI verification ────────────────────────────────

/// Registers the connection profile and the credentials **into the actual save locations** (for
/// GUI verification).
///
/// The connection dialog contains self-drawn controls that synthesized key input does not reach,
/// so a verification that opens `s3://` from the GUI needs a connection registered in advance.
/// Run this test and then start the app with `s3://KEY@host:port/bucket`.
///
/// **Unlike the other tests it writes into the real data area**, so it runs only when the
/// environment variables are all present.
#[test]
#[ignore]
fn live_register_connection_for_gui() {
    let config = live_or_skip!();
    let connections = S3Connections::new();
    connections
        .probe_auth(
            &config.host,
            config.port,
            config.secure,
            Some(config.bucket.as_str()),
            &config.credential(),
        )
        .expect("probe_auth (advance verification of the credentials)");
    connections
        .register(
            &config.host,
            config.port,
            config.secure,
            config.credential(),
            true,
        )
        .expect("register");

    // Right after registering, it can be resolved by a route that does not go through the cache
    // (a separate instance), i.e. the profile JSON and the DPAPI credentials have actually been
    // persisted.
    let fresh = S3Connections::new();
    let fs = fresh
        .resolve(
            &config.host,
            config.port,
            &config.access_key_id,
            config.secure,
        )
        .expect("it must resolve from the saved profile / credentials");
    let buckets = collect_directory(fs.as_ref(), Path::new("/")).expect("list_directory");
    assert!(
        buckets.iter().any(|b| b.name == config.bucket),
        "the bucket list must be obtainable with the restored connection: {:?}",
        buckets.iter().map(|b| &b.name).collect::<Vec<_>>()
    );
    eprintln!(
        "registered: s3{}://{}@{}:{}/{}",
        if config.secure { "" } else { "http" },
        config.access_key_id,
        config.host,
        config.port,
        config.bucket
    );
}

/// #2627: On a real server, `create_file` does not change the contents of an existing key
/// (`If-None-Match: *` → 412).
#[test]
#[ignore]
fn live_exclusive_create_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let existing = work.join("exists.txt");
    write_file(&fs, &existing, b"original");

    let result = writable.create_file(&work, "exists.txt", None);
    let content = read_file(&fs, &existing);
    let created = writable.create_file(&work, "fresh.txt", None);

    let fresh_exists = fs.exists(&work.join("fresh.txt"));
    cleanup(&fs, &work);

    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(content, b"original", "existing content must be untouched");
    assert!(created.is_ok(), "a new name must be created: {created:?}");
    assert!(fresh_exists);
}
