//! Live verification against a real FTP / FTPS server (#871, `#[ignore]`, not part of CI).
//!
//! Against the public test server `test.rebex.net` (read-only, user=demo / pass=password), it
//! verifies the end-to-end flow through the [`FtpConnections`] holder (profile / credential
//! registration → lazy connection → listing → download). It checks both plain FTP and Explicit
//! FTPS (certificate TOFU).
//!
//! It depends on an external network and a third-party server, so it is not run by default.
//! Manual run:
//! `cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture`
//!
//! # For a writable server (#1828)
//!
//! `MFMT` (rewriting the modified time) cannot be measured on rebex (read-only). Separate tests are
//! provided that run only when a **writable FTP server** is specified through environment
//! variables (the same approach as WebDAV (#870) / S3 (#407)):
//!
//! ```text
//! $env:NEXTFILER_FTP_HOST="127.0.0.1"; $env:NEXTFILER_FTP_PORT="21"
//! $env:NEXTFILER_FTP_USER="tester";    $env:NEXTFILER_FTP_PASS="testpass"
//! $env:NEXTFILER_FTP_DIR="/upload"     # a writable directory (default "/")
//! cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
//! ```
//!
//! If the same server is Explicit FTPS, adding `$env:NEXTFILER_FTP_SECURE="1"` as well also runs
//! the FTPS-only test (the 0-byte `STOR` of #2901) (tests that assume plain text fail on a server
//! that requires FTPS).

use crate::domain::credential::Credential;
use crate::domain::file_system::collect_directory;
use crate::infrastructure::cert_tofu::TrustedCertsStore;
use crate::infrastructure::ftp_filesystem::connections::FtpConnections;
use crate::infrastructure::ftp_filesystem::repository::FtpConnectionRepository;
use std::path::Path;
use std::sync::Arc;

const HOST: &str = "test.rebex.net";
const PORT: u16 = 21;
const USER: &str = "demo";
const PASS: &str = "password";

/// A holder at temporary paths (the real data directory is not polluted).
fn temp_holder() -> (tempfile::TempDir, FtpConnections) {
    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("ftp_trusted_certs.json"),
    ));
    let repo = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
    (dir, FtpConnections::with_parts(trusted, repo))
}

fn creds() -> Credential {
    Credential::UsernamePassword {
        username: USER.to_string(),
        domain: None,
        password: PASS.to_string(),
    }
}

#[test]
#[ignore = "requires network access to test.rebex.net (public FTP test server)"]
fn live_plain_ftp_register_list_and_download() {
    let (_d, h) = temp_holder();

    // Plain FTP has no certificate step. register → obtain the lazily connecting FS.
    let fs = h
        .register(HOST, PORT, USER, false, creds(), false)
        .expect("register plain ftp");

    // There is a pub directory directly under the root.
    let root = collect_directory(fs.as_ref(), Path::new("/")).expect("list root");
    let names: std::collections::BTreeSet<_> = root.iter().map(|i| i.name.as_str()).collect();
    assert!(
        names.contains("pub"),
        "root should contain 'pub'; got {names:?}"
    );

    // There is a readme.txt in /pub/example.
    let example = collect_directory(fs.as_ref(), Path::new("/pub/example")).expect("list example");
    let ex_names: std::collections::BTreeSet<_> = example.iter().map(|i| i.name.as_str()).collect();
    assert!(
        ex_names.contains("readme.txt"),
        "expected readme.txt; got {ex_names:?}"
    );

    // `stat` that looks up the parent's LIST by name (#2162): an existing item is `Ok(true)`, and
    // an absent one is `Ok(false)` because "every line parsed and the name is absent". An `Err`
    // means the real server's LIST has a line that cannot be parsed.
    assert!(
        fs.try_exists(Path::new("/pub/example/readme.txt"))
            .expect("stat readme")
    );
    assert!(
        !fs.try_exists(Path::new("/pub/example/no-such-file-2162.txt"))
            .expect("stat missing: every LIST line should parse on rebex")
    );

    // Download readme.txt and read its contents.
    use std::io::Read;
    let mut reader = fs
        .open_read(Path::new("/pub/example/readme.txt"))
        .expect("open readme");
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).expect("read readme");
    assert!(!buf.is_empty(), "readme.txt should not be empty");
    println!("plain FTP readme.txt: {} bytes", buf.len());
}

/// Measures `MFMT` (#1828) on a writable real FTP server.
///
/// **It looks at two things that a mock cannot measure in principle**: (1) whether the server
/// accepts `MFMT` (it is an optional extension, so servers that do not implement it really exist),
/// and (2) **whether it also works on directories** (the target that the folder time preservation
/// of #1486 actually uses; some servers allow only files).
///
/// The written-back value is confirmed through the listing derived from `LIST` — that is, matched
/// along the route the app actually sees. However, **`LIST` drops the time of entries older than 6
/// months and replaces it with the year** (`May 17  2023`), so the matching is done **by day**.
/// Putting "a date-time within 6 months" in a constant would make a time bomb that fails the test
/// from the day that constant gets old, so it takes what can be pinned rather than precision.
#[test]
#[ignore = "requires a writable FTP server (set NEXTFILER_FTP_* env vars)"]
fn live_update_modified_time_over_ftp() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    let (_d, h) = temp_holder();
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            false,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftp");
    let writable = fs.as_writable().expect("FTP must be writable");

    assert_eq!(
        writable.timestamp_change_support(),
        crate::domain::file_system::TimestampSupport::ModifiedOnly,
        "FTP declares MFMT support"
    );

    // 2023-05-17T09:41:00Z. Seconds are set to 0 because the comparison is by minute.
    let wanted = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_684_316_460);

    // ── File ────────────────────────────────────────────────────────────
    let file = join(&env.dir, "nextfiler-mfmt-test.txt");
    writable
        .create_file(Path::new(&env.dir), "nextfiler-mfmt-test.txt", None)
        .expect("create test file");
    let file_result = writable.update_timestamps(Path::new(&file), None, Some(wanted), None, None);
    println!("MFMT on file  -> {file_result:?}");
    if file_result.is_ok() {
        let got = fs
            .get_item(Path::new(&file))
            .expect("stat file")
            .last_modified;
        println!("  read back: {got:?} (wanted {wanted:?})");
        assert_eq!(
            got.map(to_days),
            Some(to_days(wanted)),
            "the server should report the timestamp we wrote"
        );
    }

    // ── Directory ───────────────────────────────────────────────────────
    let dir = join(&env.dir, "nextfiler-mfmt-test-dir");
    writable
        .create_dir(Path::new(&env.dir), "nextfiler-mfmt-test-dir", None)
        .expect("create test dir");
    let dir_result = writable.update_timestamps(Path::new(&dir), None, Some(wanted), None, None);
    println!("MFMT on dir   -> {dir_result:?}");
    if dir_result.is_ok() {
        let got = fs
            .get_item(Path::new(&dir))
            .expect("stat dir")
            .last_modified;
        println!("  read back: {got:?} (wanted {wanted:?})");
    }

    // Cleanup (after the main results have been produced, even on failure).
    let _ = writable.delete_items(&[std::path::PathBuf::from(&file)], None, None, None, None);
    let _ = writable.delete_items(&[std::path::PathBuf::from(&dir)], None, None, None, None);

    // A server that does not work on files should return `Unsupported` (it must not silently
    // succeed).
    if let Err(e) = file_result {
        assert!(
            matches!(e, crate::domain::error::AppError::Unsupported),
            "an MFMT-less server must report Unsupported, got {e:?}"
        );
    }
}

/// `remove_empty_dir` (#2029) rides on `RMD` — a directory with children gets `Err` and keeps its
/// children, and an empty directory is removed with `Ok(Removed)`.
///
/// `RMD` refusing a non-empty directory is not laid down by RFC 959 but a property that the major
/// servers (vsftpd / ProFTPD / pyftpdlib / IIS) implement as equivalent to `rmdir(2)`, so it is
/// **measured on a real server** (there is no in-process FTP server). Measured 2026-09-12:
/// pyftpdlib 2.2.0 returned `550 Directory not empty.` with children, and the `RMD` after emptying
/// it went through with 250.
#[test]
#[ignore = "requires a writable FTP server (set NEXTFILER_FTP_* env vars)"]
fn live_remove_empty_dir_over_ftp() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    let (_d, h) = temp_holder();
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            false,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftp");
    let writable = fs.as_writable().expect("FTP must be writable");

    let dir = join(&env.dir, "nextfiler-rmd-test-dir");
    let child = join(&dir, "child.txt");
    writable
        .create_dir(Path::new(&env.dir), "nextfiler-rmd-test-dir", None)
        .expect("create test dir");
    writable
        .create_file(Path::new(&dir), "child.txt", None)
        .expect("create child file");

    // A directory with children is refused. The child remains.
    let refused = writable.remove_empty_dir(Path::new(&dir));
    println!("RMD on non-empty dir -> {refused:?}");
    let child_survived = fs.exists(Path::new(&child));

    // Empty it, then remove it.
    let _ = writable.delete_items(&[std::path::PathBuf::from(&child)], None, None, None, None);
    let removed = writable.remove_empty_dir(Path::new(&dir));
    println!("RMD on empty dir     -> {removed:?}");
    let dir_gone = !fs.exists(Path::new(&dir));

    // Cleanup (in case it remained without being refused).
    let _ = writable.delete_items(&[std::path::PathBuf::from(&dir)], None, None, None, None);

    assert!(
        refused.is_err(),
        "a non-empty directory must not be removed"
    );
    assert!(child_survived, "the child must survive the refused RMD");
    assert_eq!(
        removed.expect("an empty directory must be removable"),
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    assert!(dir_gone, "the emptied directory must be gone");
}

/// Connection information of a writable server (environment variables).
struct LiveFtpEnv {
    host: String,
    port: u16,
    user: String,
    pass: String,
    dir: String,
}

impl LiveFtpEnv {
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_FTP_HOST").ok()?;
        Some(Self {
            host,
            port: std::env::var("NEXTFILER_FTP_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(PORT),
            user: std::env::var("NEXTFILER_FTP_USER").unwrap_or_else(|_| "anonymous".to_string()),
            pass: std::env::var("NEXTFILER_FTP_PASS").unwrap_or_default(),
            dir: std::env::var("NEXTFILER_FTP_DIR").unwrap_or_else(|_| "/".to_string()),
        })
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// `LIST` has no time for old entries, so the comparison is done rounded to days.
fn to_days(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
}

#[test]
#[ignore = "requires network access to test.rebex.net (public FTPS test server)"]
fn live_ftps_tofu_probe_trust_and_list() {
    let (_d, h) = temp_holder();

    // Certificate TOFU: probe → not yet registered so New → register trust.
    let captured = h.probe_cert(HOST, PORT).expect("probe cert");
    println!(
        "FTPS cert fingerprint: {} (status {:?})",
        captured.fingerprint, captured.status
    );
    h.trust_cert(HOST, PORT, &captured.fingerprint)
        .expect("trust cert");

    // register over FTPS → obtain the lazily connecting FS.
    let fs = h
        .register(HOST, PORT, USER, true, creds(), false)
        .expect("register ftps");

    let root = collect_directory(fs.as_ref(), Path::new("/")).expect("list root over ftps");
    let names: std::collections::BTreeSet<_> = root.iter().map(|i| i.name.as_str()).collect();
    assert!(
        names.contains("pub"),
        "ftps root should contain 'pub'; got {names:?}"
    );

    // The second probe becomes Match (trust already registered).
    let again = h.probe_cert(HOST, PORT).expect("probe cert again");
    assert_eq!(
        again.status,
        crate::infrastructure::cert_tofu::CertStatus::Match,
        "second probe should match the trusted cert"
    );
}

/// A publicly trusted FTPS certificate is recognized as such, and a Strict connection gets through
/// without any trust record (#3223). The store is a temporary one, so nothing is recorded.
#[test]
#[ignore = "requires network access to test.rebex.net (public FTPS test server)"]
fn live_ftps_public_certificate_needs_no_trust_record() {
    let (_d, h) = temp_holder();
    let captured = h.probe_cert(HOST, PORT).expect("probe cert");
    println!(
        "FTPS cert: subject {:?}, issuer {:?}, platform_trusted {}",
        captured.subject, captured.issuer, captured.platform_trusted
    );
    assert!(
        captured.platform_trusted,
        "Windows should verify the public certificate of {HOST}"
    );
    assert!(captured.accepted_without_prompt());
    assert!(!captured.subject.is_empty() && !captured.issuer.is_empty());
    assert_ne!(captured.subject, captured.issuer, "not self-signed");

    // No trust_cert: the Strict connection is accepted on Windows' verdict alone.
    let fs = h
        .register(HOST, PORT, USER, true, creds(), false)
        .expect("register ftps");
    collect_directory(fs.as_ref(), Path::new("/")).expect("list root over ftps without a record");
    assert!(h.trusted_certs().get(HOST, PORT).is_none());
}

/// Measures, on a writable real FTPS server, that a 0-byte `STOR` is finalized promptly (#2901).
///
/// Runs only when `NEXTFILER_FTP_SECURE=1` is added (the certificate is trusted through the TOFU
/// probe). Before the fix, `create_file` and a 0-byte `open_write` stalled for 30 seconds against
/// pyftpdlib 2.2.0 (`TLS_FTPHandler`, `tls_data_required=True`) and failed with `TimedOut`
/// (measured 2026-10-31). The mock (`ftps_server` in `transfer.rs`) only returns the RST as a 426,
/// so that a real server really does not wait is confirmed here.
#[test]
#[ignore = "requires a writable FTPS server (set NEXTFILER_FTP_* env vars and NEXTFILER_FTP_SECURE=1)"]
fn live_empty_upload_over_ftps() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    if std::env::var("NEXTFILER_FTP_SECURE").as_deref() != Ok("1") {
        println!("NEXTFILER_FTP_SECURE is not 1; skipping");
        return;
    }
    let budget = std::time::Duration::from_secs(2);
    let (_d, h) = temp_holder();
    let captured = h.probe_cert(&env.host, env.port).expect("probe cert");
    h.trust_cert(&env.host, env.port, &captured.fingerprint)
        .expect("trust cert");
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            true,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftps");
    let writable = fs.as_writable().expect("FTPS must be writable");

    let created = join(&env.dir, "nextfiler-2901-create.txt");
    let started = std::time::Instant::now();
    let result = writable.create_file(Path::new(&env.dir), "nextfiler-2901-create.txt", None);
    let create_elapsed = started.elapsed();
    println!("create_file -> {result:?} in {create_elapsed:?}");
    result.expect("create_file over FTPS");

    let written = join(&env.dir, "nextfiler-2901-empty.bin");
    let started = std::time::Instant::now();
    let result = (|| -> std::io::Result<()> {
        let mut w = writable
            .open_write(Path::new(&written), Some(0), None, None)
            .map_err(std::io::Error::other)?;
        std::io::Write::flush(&mut w)
    })();
    let write_elapsed = started.elapsed();
    println!("open_write(0 bytes)+flush -> {result:?} in {write_elapsed:?}");
    result.expect("0-byte upload over FTPS");

    // Clean up before verifying (so nothing is left on the server even on failure).
    let sizes: Vec<_> = [&created, &written]
        .into_iter()
        .map(|path| (path, fs.get_item(Path::new(path)).map(|item| item.size)))
        .collect();
    let _ = writable.delete_items(
        &[
            std::path::PathBuf::from(&created),
            std::path::PathBuf::from(&written),
        ],
        None,
        None,
        None,
        None,
    );
    for (path, size) in sizes {
        assert_eq!(
            size.expect("stat uploaded file"),
            0,
            "{path} should be empty"
        );
    }
    assert!(
        create_elapsed < budget,
        "create_file took {create_elapsed:?}"
    );
    assert!(
        write_elapsed < budget,
        "0-byte upload took {write_elapsed:?}"
    );
}
