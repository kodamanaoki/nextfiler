//! Live verification against a real SFTP server (OpenSSH / atmoz/sftp) (#539).
//!
//! The in-process server ([`super::server_test`]) is russh's own server implementation, so
//! interoperability with the behavior specific to **a real OpenSSH** (the readdir format, the
//! permission representation, UTF-8 names, chroot, and so on) needs to be confirmed separately.
//! These tests connect for real to a local development SFTP server and verify the read route.
//!
//! They are not run in CI (they depend on an external server), hence `#[ignore]`. How to run:
//!
//! ```text
//! # Start the development server beforehand: cd C:/tmp/sftp-devserver && docker compose up -d
//! cargo test --lib sftp_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! The expected server (`C:\tmp\sftp-devserver`, atmoz/sftp):
//! - `127.0.0.1:2222`, user `tester` / password `testpass`
//! - the fixed ed25519 host key fingerprint `SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I`
//! - in `/upload`: `hello.txt`(41B) / `sub/nested.bin`(200B) / `日本語.txt`(55B)

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::{Credential, CredentialKind};
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{HostKeyStatus, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Builder;

const HOST: &str = "127.0.0.1";
const PORT: u16 = 2222;
const USER: &str = "tester";
const PASSWORD: &str = "testpass";
const EXPECTED_FINGERPRINT: &str = "SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I";

fn client_runtime() -> Arc<SftpRuntime> {
    Arc::new(SftpRuntime::new(
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    ))
}

fn profile() -> ConnectionProfile {
    ConnectionProfile {
        scheme: "sftp".to_string(),
        host: HOST.to_string(),
        port: Some(PORT),
        path: None,
        username: Some(USER.to_string()),
        domain: None,
        display_name: None,
        credential_kind: Some(CredentialKind::UsernamePassword),
    }
}

fn credential() -> Credential {
    Credential::UsernamePassword {
        username: USER.to_string(),
        domain: None,
        password: PASSWORD.to_string(),
    }
}

/// Measures rewriting the modified time (#1828) against a real OpenSSH.
///
/// The in-process server ([`super::server_test`]) is russh's own implementation, so it cannot
/// measure **how a real server interprets `SSH_FXP_SETSTAT`**. Two things are checked here:
/// (1) whether it accepts a SETSTAT with only `ACMODTIME` raised (whether not sending the size or
/// the mode is interpreted as "do not change") and (2) **whether it works on directories too**
/// (the target that the folder-time preservation of #1486 actually uses).
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_update_modified_time_against_real_openssh() {
    let fs = connect();

    // Create the targets as throwaways (rewriting the seeded files would affect the other live
    // tests).
    let dir = PathBuf::from("/upload/nextfiler-1828");
    let file = PathBuf::from("/upload/nextfiler-1828/stamp.txt");
    let _ = fs.delete_items(std::slice::from_ref(&dir), None, None, None, None);
    fs.create_dir(Path::new("/upload"), "nextfiler-1828", None)
        .expect("create test dir");
    fs.create_file(&dir, "stamp.txt", None)
        .expect("create test file");

    // 2023-05-17T09:41:23Z. A real server keeps it down to the second.
    let wanted = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_684_316_483);

    // (1) A file. The size is not sent, so the contents are not lost.
    fs.update_timestamps(&file, None, Some(wanted), None, None)
        .expect("real OpenSSH should accept an ACMODTIME-only SETSTAT");
    let after = fs.get_item(&file).expect("stat file");
    assert_eq!(after.last_modified, Some(wanted));
    assert_eq!(after.size, 0, "SETSTAT must not truncate the file");

    // (2) A directory.
    fs.update_timestamps(&dir, None, Some(wanted), None, None)
        .expect("real OpenSSH should accept SETSTAT on a directory");
    assert_eq!(
        fs.get_item(&dir).expect("stat dir").last_modified,
        Some(wanted)
    );

    fs.delete_items(&[dir], None, None, None, None)
        .expect("clean up");
}

/// Returns a connected file system with the host key TOFU already done.
fn connect() -> ConnectionFileSystem<SftpProvider> {
    let runtime = client_runtime();
    // It is enough for known_hosts to live in an in-process store (it is not re-read on every
    // connection).
    let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime, known_hosts.clone());
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();
    ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), Some(credential())))
}

#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_read_against_real_openssh() {
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    // 1) TOFU probe: the host key fingerprint of a real OpenSSH must match our computation.
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    assert_eq!(captured.status, HostKeyStatus::New);
    assert_eq!(
        captured.fingerprint, EXPECTED_FINGERPRINT,
        "computed fingerprint must match the server's advertised ed25519 fingerprint"
    );
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();

    // 2) Build a file system that connects with password authentication.
    let pool = ConnectionPool::new(provider, profile(), Some(credential()));
    let fs = ConnectionFileSystem::new(pool);

    // 3) List /upload (UTF-8 names, telling directories apart, sizes).
    let items = collect_directory(&fs, Path::new("/upload")).unwrap();
    let names: std::collections::BTreeSet<_> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains("hello.txt"), "got {names:?}");
    assert!(names.contains("sub"), "got {names:?}");
    assert!(
        names.contains("日本語.txt"),
        "UTF-8 file name must round-trip; got {names:?}"
    );
    let sub = items.iter().find(|i| i.name == "sub").unwrap();
    assert!(sub.is_dir(), "sub must be a directory");
    let hello = items.iter().find(|i| i.name == "hello.txt").unwrap();
    assert!(!hello.is_dir());
    assert_eq!(hello.size, 41);

    // 4) List the subdirectory.
    let sub_items = collect_directory(&fs, Path::new("/upload/sub")).unwrap();
    assert_eq!(sub_items.len(), 1);
    assert_eq!(sub_items[0].name, "nested.bin");
    assert_eq!(sub_items[0].size, 200);

    // 5) stat.
    let stat = fs.get_item(Path::new("/upload/hello.txt")).unwrap();
    assert_eq!(stat.size, 41);

    // 6) Download (open_read → read everything).
    let mut reader = fs.open_read(Path::new("/upload/hello.txt")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf.len(), 41);
    assert!(
        buf.starts_with(b"Hello, SFTP! (nextfiler #539 dev server)"),
        "unexpected content: {:?}",
        String::from_utf8_lossy(&buf)
    );

    // 7) A binary file is also read without corruption.
    let mut reader = fs.open_read(Path::new("/upload/sub/nested.bin")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf.len(), 200);
}

/// The write route against a real OpenSSH (Phase 3): mkdir → open_write → read back →
/// rename → recursive delete. A unique subdirectory for the test is created under `/upload` and
/// deleted at the end so the server is not polluted.
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_write_against_real_openssh() {
    use std::io::Write;

    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();
    let pool = ConnectionPool::new(provider, profile(), Some(credential()));
    let fs = ConnectionFileSystem::new(pool);

    // A unique test directory (to avoid collisions and leftovers). The process ID is mixed in.
    let dir_name = format!("nf539-write-{}", std::process::id());
    let dir = format!("/upload/{dir_name}");
    // Delete any leftovers from the last run (it is fine if they do not exist).
    let _ = fs.delete_items(&[PathBuf::from(&dir)], None, None, None, None);

    fs.create_dir(Path::new("/upload"), &dir_name, None)
        .unwrap();
    assert!(fs.exists(Path::new(&dir)));

    // Upload with open_write, read it back, and confirm it matches.
    let file_path = format!("{dir}/payload.bin");
    let payload: Vec<u8> = (0u8..=255).cycle().take(9000).collect();
    {
        let mut writer = fs
            .open_write(
                Path::new(&file_path),
                Some(payload.len() as u64),
                None,
                None,
            )
            .unwrap();
        writer.write_all(&payload).unwrap();
        writer.flush().unwrap();
    }
    let stat = fs.get_item(Path::new(&file_path)).unwrap();
    assert_eq!(stat.size, payload.len() as u64);
    let mut reader = fs.open_read(Path::new(&file_path)).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(
        buf, payload,
        "uploaded bytes must round-trip on real OpenSSH"
    );

    // rename (the server-side POSIX rename).
    fs.rename(Path::new(&file_path), "renamed.bin", None)
        .unwrap();
    assert!(!fs.exists(Path::new(&file_path)));
    assert!(fs.exists(Path::new(&format!("{dir}/renamed.bin"))));

    // Cleanup: recursively delete the directory that has contents.
    fs.delete_items(&[PathBuf::from(&dir)], None, None, None, None)
        .unwrap();
    assert!(!fs.exists(Path::new(&dir)));
}

/// #2627: On a real OpenSSH, `create_file` does not change an existing file (O_EXCL).
/// OpenSSH with SFTPv3 is expected to return a collision with an existing file as the generic
/// `SSH_FX_FAILURE`, and the implementation looks up the existence with stat and reinterprets it
/// as `AlreadyExists` — that reinterpretation is backed up here.
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_exclusive_create_keeps_existing_content() {
    use crate::domain::error::AppError;
    use std::io::Write;

    let fs = connect();
    let name = format!("nf2627-{}.txt", std::process::id());
    let fresh = format!("nf2627-fresh-{}.txt", std::process::id());
    let existing = PathBuf::from(format!("/upload/{name}"));
    let fresh_path = PathBuf::from(format!("/upload/{fresh}"));
    let _ = fs.delete_items(
        &[existing.clone(), fresh_path.clone()],
        None,
        None,
        None,
        None,
    );

    {
        let mut writer = fs.open_write(&existing, Some(8), None, None).unwrap();
        writer.write_all(b"original").unwrap();
        writer.flush().unwrap();
    }

    let result = fs.create_file(Path::new("/upload"), &name, None);
    let content = {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut fs.open_read(&existing).unwrap(), &mut buf).unwrap();
        buf
    };
    let created = fs.create_file(Path::new("/upload"), &fresh, None);

    let _ = fs.delete_items(&[existing, fresh_path], None, None, None, None);

    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(content, b"original", "existing content must be untouched");
    assert!(created.is_ok(), "a new name must be created: {created:?}");
}

/// #2805: On a real OpenSSH, even when copying with [Overwrite] to an alias through a symbolic
/// link, the source is skipped rather than truncated. The existing `self.txt` at the destination
/// `/upload/2805link` (→ `2805real`) is the source itself, but the path strings differ —
/// they are known to be the same only after `canonicalize_path` resolves them with `realpath`.
///
/// **The link cannot be created by this test** (the SFTP client has no entry point for symlinks).
/// Create it on the server side beforehand:
///
/// ```text
/// docker exec nextfiler-sftp sh -c 'cd /home/tester/upload && mkdir -p 2805real && ln -sfn 2805real 2805link && chown -R tester:users 2805real'
/// ```
///
/// Failing condition: it proceeds to overwrite without looking up `realpath`, and the source is
/// truncated to 0 bytes (the result does not become `Skipped`).
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 with /upload/2805link -> 2805real"]
fn live_copy_through_a_symlink_skips_the_source_itself() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::tests::mocks::FixedChoiceDelegate;
    use std::io::Write;

    let fs = connect();
    assert!(
        fs.get_item(Path::new("/upload/2805link"))
            .is_ok_and(|i| i.is_dir()),
        "/upload/2805link -> 2805real must exist on the server (see the doc comment)"
    );
    let name = format!("nf2805-{}.txt", std::process::id());
    let src = PathBuf::from(format!("/upload/2805real/{name}"));
    let payload = b"source-through-symlink".to_vec();
    {
        let mut writer = fs
            .open_write(&src, Some(payload.len() as u64), None, None)
            .unwrap();
        writer.write_all(&payload).unwrap();
        writer.flush().unwrap();
    }
    assert!(
        fs.exists(Path::new(&format!("/upload/2805link/{name}"))),
        "the alias must show the same file"
    );

    let fs: Arc<dyn FileSystem> = Arc::new(fs);
    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![src.clone()],
        None,
        None,
        fs.clone(),
        PathBuf::from("/upload/2805link"),
        fs.clone(),
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    let content = {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut fs.open_read(&src).unwrap(), &mut buf).unwrap();
        buf
    };
    let _ = fs
        .as_writable()
        .unwrap()
        .delete_items(&[src], None, None, None, None);

    result.expect("skipping the source itself is not a failure");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "{:?}",
        outcomes[0].kind
    );
    assert_eq!(content, payload, "the source must not be truncated");
}
