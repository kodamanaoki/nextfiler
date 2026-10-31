//! Live verification against a real Seafile server (#2537, `#[ignore]`, not covered by CI).
//!
//! A mock server (mockito) returns only **the responses we decided on**, so this verifies
//! end-to-end against a real Seafile. In particular, whether the FS correctly handles **the quirks
//! found by measurement** — "a conflict is silently renamed to `x (1)`", "listing an encrypted
//! library is a 200 with an empty array", "`fileops` splitting on `:`" — can be known only here.
//!
//! # The connection target is given by environment variables
//!
//! The same policy as S3 (#407). A library cannot be created from a test, so **the repo_id of a
//! library prepared in advance** is passed (writes go only under
//! `/<repo_id>/nextfiler-live-<pid>-<tag>/`, which is deleted at the end):
//!
//! ```text
//! set NEXTFILER_SEAFILE_HOST=127.0.0.1
//! set NEXTFILER_SEAFILE_PORT=8000
//! set NEXTFILER_SEAFILE_PLAIN=1                  # when given, seafilehttp:// (plain HTTP)
//! set NEXTFILER_SEAFILE_USER=tester@example.com
//! set NEXTFILER_SEAFILE_PASSWORD=...
//! set NEXTFILER_SEAFILE_REPO=<repo_id>           # the library to write to (normal)
//! set NEXTFILER_SEAFILE_REPO2=<repo_id>          # a second one for crossing libraries (may have the same name as REPO)
//! set NEXTFILER_SEAFILE_ENC_REPO=<repo_id>       # an encrypted library (locked)
//! set NEXTFILER_SEAFILE_OTP_USER=...             # optional: a user with 2FA
//! set NEXTFILER_SEAFILE_OTP_PASSWORD=...
//! set NEXTFILER_SEAFILE_OTP_KEY_HEX=...          # the TOTP key (hex; SHA1, 30 seconds, 6 digits)
//! cargo test --lib seafile_filesystem::live_server_test -- --ignored --nocapture \
//!     --test-threads=1 --skip live_register_connection_for_gui
//! ```
//!
//! If the environment variables are not set, **a test exits successfully without verifying
//! anything**. The 2FA tests run only when `_OTP_*` are all present. Deleted items remain in the
//! library's trash on the server side (because there is no API that permanently deletes a single
//! item; they can be emptied from the web).
//!
//! The normal tests only obtain a token by signing in and **write nothing to the real data area**.
//! Only [`live_register_connection_for_gui`] writes to the real data area (the connection profile
//! and the DPAPI token), so run it alone with `--exact` without mixing it with the other tests.

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::seafile_filesystem::client::{SeafileClient, SeafileEndpoint};
use crate::infrastructure::seafile_filesystem::connections::{
    LoginOutcome, SeafileConnections, endpoint_profile,
};
use crate::infrastructure::seafile_filesystem::filesystem::SeafileFileSystem;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ENCRYPTED;

/// The connection settings read from environment variables.
struct LiveConfig {
    host: String,
    port: u16,
    secure: bool,
    user: String,
    password: String,
    repo: String,
    repo2: String,
    enc_repo: String,
}

impl LiveConfig {
    /// Reads from environment variables. `None` if a required item is missing (the test is
    /// skipped).
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_SEAFILE_HOST").ok()?;
        let secure = std::env::var("NEXTFILER_SEAFILE_PLAIN").is_err();
        let port = std::env::var("NEXTFILER_SEAFILE_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| SeafileEndpoint::default_port(secure));
        Some(Self {
            host,
            port,
            secure,
            user: std::env::var("NEXTFILER_SEAFILE_USER").ok()?,
            password: std::env::var("NEXTFILER_SEAFILE_PASSWORD").ok()?,
            repo: std::env::var("NEXTFILER_SEAFILE_REPO").ok()?,
            repo2: std::env::var("NEXTFILER_SEAFILE_REPO2").ok()?,
            enc_repo: std::env::var("NEXTFILER_SEAFILE_ENC_REPO").ok()?,
        })
    }

    fn connections(&self) -> SeafileConnections {
        SeafileConnections::new()
    }

    /// Signs in and obtains an API token.
    fn token(&self) -> String {
        match self
            .connections()
            .login(
                &self.host,
                self.port,
                self.secure,
                &self.user,
                &self.password,
                None,
            )
            .expect("login")
        {
            LoginOutcome::Token(token) => token,
            LoginOutcome::OtpRequired => panic!("the test user should be without 2FA"),
        }
    }

    fn filesystem(&self) -> Arc<SeafileFileSystem> {
        let client = SeafileClient::new(
            SeafileEndpoint {
                host: self.host.clone(),
                port: self.port,
                secure: self.secure,
            },
            Some(self.token()),
        )
        .expect("failed to build the Seafile client");
        Arc::new(SeafileFileSystem::new(
            Arc::new(client),
            format!("{}:{}", self.host, self.port),
        ))
    }
}

/// The caller skips if the environment variables are absent.
macro_rules! live_or_skip {
    () => {
        match LiveConfig::from_env() {
            Some(config) => config,
            None => {
                eprintln!("skipping because NEXTFILER_SEAFILE_* is not set");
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

/// A work folder dedicated to this test run. **It is deleted when dropped (even on a panic).**
struct WorkDir {
    fs: Arc<SeafileFileSystem>,
    path: PathBuf,
}

impl WorkDir {
    /// Creates `/<repo_id>/nextfiler-live-<pid>-<tag>` (a different name per test so that they are
    /// independent).
    fn create(fs: &Arc<SeafileFileSystem>, repo_id: &str, tag: &str) -> Self {
        let name = format!("nextfiler-live-{}-{tag}", std::process::id());
        let parent = PathBuf::from(format!("/{repo_id}"));
        let path = writable(fs)
            .create_dir(&parent, &name, None)
            .expect("creating the work folder");
        Self {
            fs: fs.clone(),
            path,
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        mkdir(&self.fs, &self.path, name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable() {
            let _ = w.delete_items(std::slice::from_ref(&self.path), None, None, None, None);
        }
    }
}

fn writable(fs: &SeafileFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().expect("Seafile is writable")
}

fn mkdir(fs: &SeafileFileSystem, parent: &Path, name: &str) -> PathBuf {
    writable(fs)
        .create_dir(parent, name, None)
        .unwrap_or_else(|e| panic!("create_dir {name}: {e}"))
}

fn write_file(fs: &SeafileFileSystem, path: &Path, body: &[u8], hint: bool) {
    let mut writer = writable(fs)
        .open_write(path, hint.then_some(body.len() as u64), None, None)
        .expect("open_write");
    // Write in small pieces (so that the stream through the channel is actually exercised).
    for chunk in body.chunks(64 * 1024) {
        writer.write_all(chunk).expect("write_all");
    }
    writer.flush().expect("flush");
}

fn read_file(fs: &SeafileFileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn list(fs: &SeafileFileSystem, dir: &Path) -> Vec<FileItem> {
    collect_directory(fs, dir).expect("list_directory")
}

fn names(fs: &SeafileFileSystem, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = list(fs, dir).into_iter().map(|i| i.name).collect();
    v.sort();
    v
}

fn copy(
    fs: &SeafileFileSystem,
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .copy_items(
            srcs,
            None,
            dest_names,
            dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .map(|_| ())
}

fn mv(
    fs: &SeafileFileSystem,
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .move_items(
            srcs,
            None,
            dest_names,
            dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .map(|_| ())
}

/// The TOTP of RFC 6238 (SHA1, 30 seconds, 6 digits). The key is hex.
fn totp_now(key_hex: &str) -> String {
    let key = hex::decode(key_hex).expect("hex key");
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let counter = (secs / 30).to_be_bytes();
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&key).expect("hmac key");
    mac.update(&counter);
    let digest = mac.finalize().into_bytes();
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let code = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) % 1_000_000;
    format!("{code:06}")
}

/// A reproducible pseudo-random byte sequence (a body that compresses poorly).
fn pattern(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

// ─── Authentication ───────────────────────────────────────────────────

/// A token is obtained by signing in and `ping` succeeds. A wrong password is an authentication
/// error.
#[test]
#[ignore]
fn live_login_returns_token_and_ping_succeeds() {
    let config = live_or_skip!();
    let connections = config.connections();
    let token = config.token();
    assert_eq!(token.len(), 40, "the token is 40 hex digits: {token}");
    connections
        .probe_auth(&config.host, config.port, config.secure, &token)
        .expect("probe_auth");

    let err = connections
        .login(
            &config.host,
            config.port,
            config.secure,
            &config.user,
            "definitely-wrong-password",
            None,
        )
        .expect_err("a wrong password is rejected");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );

    let err = connections
        .probe_auth(&config.host, config.port, config.secure, &"0".repeat(40))
        .expect_err("an invalid token is rejected");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );
}

/// 2FA: without an OTP it is `OtpRequired`, a wrong OTP is an authentication error, and a correct
/// OTP gives the token.
#[test]
#[ignore]
fn live_login_two_factor() {
    let config = live_or_skip!();
    let (Ok(user), Ok(password), Ok(key)) = (
        std::env::var("NEXTFILER_SEAFILE_OTP_USER"),
        std::env::var("NEXTFILER_SEAFILE_OTP_PASSWORD"),
        std::env::var("NEXTFILER_SEAFILE_OTP_KEY_HEX"),
    ) else {
        eprintln!("skipping because NEXTFILER_SEAFILE_OTP_* is not set");
        return;
    };
    let connections = config.connections();
    let login = |otp: Option<&str>| {
        connections.login(
            &config.host,
            config.port,
            config.secure,
            &user,
            &password,
            otp,
        )
    };

    assert_eq!(
        login(None).expect("without an OTP it is OtpRequired, not an error"),
        LoginOutcome::OtpRequired
    );
    // Use a value that does not coincide with the current one as the wrong OTP.
    let current = totp_now(&key);
    let wrong = if current == "000000" {
        "111111"
    } else {
        "000000"
    };
    let err = login(Some(wrong)).expect_err("a wrong OTP is rejected");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );

    match login(Some(&totp_now(&key))).expect("a correct OTP") {
        LoginOutcome::Token(token) => assert_eq!(token.len(), 40),
        other => panic!("a token should be returned: {other:?}"),
    }
}

// ─── Library list ─────────────────────────────────────────────────────

/// **Libraries with the same name appear on separate rows with different paths.** An encrypted
/// library gets the ENCRYPTED attribute.
#[test]
#[ignore]
fn live_root_lists_same_name_libraries_as_distinct_rows() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let rows = list(&fs, Path::new("/"));
    assert!(rows.iter().all(|r| r.is_dir()), "a library is a folder row");

    let repo = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.repo)))
        .expect("REPO appears in the list");
    let repo2 = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.repo2)))
        .expect("REPO2 appears in the list");
    if config.repo != config.repo2 {
        assert_eq!(
            repo.name, repo2.name,
            "the 2 libraries for verification should have the same name"
        );
        assert_ne!(
            repo.path, repo2.path,
            "even with the same name they are distinguished by path"
        );
    }
    let same_name = rows.iter().filter(|r| r.name == repo.name).count();
    assert!(
        same_name >= 2,
        "rows with the same name are listed without collapsing: {same_name}"
    );

    let enc = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.enc_repo)))
        .expect("the encrypted library appears in the list");
    assert_ne!(
        enc.attributes & FILE_ATTRIBUTE_ENCRYPTED.0,
        0,
        "the encrypted library has the ENCRYPTED attribute"
    );
    assert_eq!(repo.attributes & FILE_ATTRIBUTE_ENCRYPTED.0, 0);
}

/// **An encrypted library gives an error instead of returning the 200 with an empty array as an
/// "empty folder".**
#[test]
#[ignore]
fn live_encrypted_library_is_refused() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    // It is rejected both before and after the metadata is cached.
    let enc_path = PathBuf::from(format!("/{}", config.enc_repo));
    let err = collect_directory(fs.as_ref(), &enc_path).expect_err("an error, not an empty list");
    eprintln!("encrypted library (no cache): {err}");
    let _ = list(&fs, Path::new("/"));
    let err = collect_directory(fs.as_ref(), &enc_path).expect_err("an error, not an empty list");
    eprintln!("encrypted library (after listing): {err}");
    let err =
        collect_directory(fs.as_ref(), &enc_path.join("sub")).expect_err("an error below it too");
    eprintln!("below the encrypted library: {err}");

    assert!(
        writable(&fs)
            .create_dir(&enc_path, "nextfiler-live-must-not-exist", None)
            .is_err(),
        "writing to an encrypted library is rejected"
    );
    assert!(
        writable(&fs)
            .open_write(&enc_path.join("x.txt"), Some(1), None, None)
            .is_err(),
        "open_write to an encrypted library is rejected"
    );
}

// ─── Writes and round trips ───────────────────────────────────────────

/// Round trip. Names containing Japanese, whitespace, `&+#%` and `(1)`, several MB, with and
/// without size_hint.
#[test]
#[ignore]
fn live_round_trip_upload_and_download() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "roundtrip");
    assert!(fs.get_item(&work.path).expect("get_item").is_dir());

    let cases = [
        (
            "日本語 ファイル & + # % (1).bin",
            3 * 1024 * 1024 + 123,
            true,
        ),
        ("a b&c+d#e%f.txt", 1500, false),
        ("plain (1).txt", 5 * 1024 * 1024 + 7, false),
        ("資料 メモ.txt", 10, true),
    ];
    for (name, len, hint) in cases {
        let body = pattern(len);
        let path = work.join(name);
        write_file(&fs, &path, &body, hint);
        let item = fs.get_item(&path).expect("get_item");
        assert_eq!(item.size, len as u64, "{name}: size");
        let downloaded = read_file(&fs, &path);
        assert!(
            downloaded == body,
            "{name}: the content matches byte for byte"
        );
    }
    let mut expected: Vec<String> = cases.iter().map(|c| c.0.to_string()).collect();
    expected.sort();
    assert_eq!(
        names(&fs, &work.path),
        expected,
        "the names are restored in the listing"
    );

    // Rewriting to the same name overwrites (no `x (1)` is added).
    write_file(&fs, &work.join("a b&c+d#e%f.txt"), b"second", true);
    assert_eq!(read_file(&fs, &work.join("a b&c+d#e%f.txt")), b"second");
    assert_eq!(
        names(&fs, &work.path),
        expected,
        "no alias is added by the overwrite"
    );
}

/// **The actual item is created even for a 0-byte file.**
#[test]
#[ignore]
fn live_zero_byte_file_is_created() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "zero");
    for hint in [true, false] {
        let name = if hint {
            "empty-hint.bin"
        } else {
            "empty-nohint.bin"
        };
        let path = work.join(name);
        write_file(&fs, &path, b"", hint);
        assert!(
            fs.exists(&path),
            "{name}: the actual item is created even for 0 bytes"
        );
        assert_eq!(fs.get_item(&path).expect("get_item").size, 0);
        assert_eq!(read_file(&fs, &path), b"");
    }
}

/// **An upload dropped without flush does not break the content of the existing file.**
#[test]
#[ignore]
fn live_aborted_upload_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "abort");
    let path = work.join("keep.txt");
    write_file(&fs, &path, b"original content", true);

    for hint in [None, Some(4 * 1024 * 1024u64)] {
        let mut writer = writable(&fs)
            .open_write(&path, hint, None, None)
            .expect("open_write");
        writer.write_all(&pattern(256 * 1024)).expect("write_all");
        drop(writer); // no flush, i.e. nothing is committed
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(
            read_file(&fs, &path),
            b"original content",
            "the existing content does not change with an aborted write (hint={hint:?})"
        );
        assert_eq!(
            names(&fs, &work.path),
            vec!["keep.txt"],
            "no alias is added either"
        );
    }

    // An aborted write to a new file creates nothing.
    let ghost = work.join("ghost.txt");
    let mut writer = writable(&fs)
        .open_write(&ghost, None, None, None)
        .expect("open_write");
    writer.write_all(b"partial").expect("write_all");
    drop(writer);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        !fs.exists(&ghost),
        "a new file that was not committed is not created"
    );
}

// ─── Create and rename ────────────────────────────────────────────────

/// **Creating or renaming to an existing name gives `AlreadyExists`**, and no `x (1)` is added on
/// the server. A rename that differs only in case goes through (the server distinguishes case).
#[test]
#[ignore]
fn live_create_and_rename_reject_existing_names() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "names");
    let w = writable(&fs);

    let dir = work.mkdir("x");
    let err = w
        .create_dir(&work.path, "x", None)
        .expect_err("an existing folder name");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    write_file(&fs, &work.join("f.txt"), b"f", true);
    let err = w
        .create_file(&work.path, "f.txt", None)
        .expect_err("an existing file name");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    let err = w
        .create_file(&work.path, "x", None)
        .expect_err("the same name as a folder");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    write_file(&fs, &work.join("g.txt"), b"g", true);
    let err = w
        .rename(&work.join("g.txt"), "f.txt", None)
        .expect_err("rename to an existing name");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    let err = w
        .rename(&dir, "f.txt", None)
        .expect_err("a folder to an existing file name");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    assert_eq!(
        names(&fs, &work.path),
        vec!["f.txt", "g.txt", "x"],
        "no `x (1)` or the like was added on the server"
    );
    assert_eq!(
        read_file(&fs, &work.join("g.txt")),
        b"g",
        "the content is unharmed by the failed rename"
    );

    // The normal cases of new creation and rename.
    let created = w
        .create_file(&work.path, "new.txt", None)
        .expect("create_file");
    assert!(fs.exists(&created));
    w.rename(&created, "renamed.txt", None).expect("rename");
    assert!(!fs.exists(&created) && fs.exists(&work.join("renamed.txt")));

    // A rename that changes only the case (a file and a folder).
    w.rename(&work.join("g.txt"), "G.txt", None)
        .expect("case-only rename (file)");
    w.rename(&dir, "X", None).expect("case-only rename (dir)");
    assert_eq!(
        names(&fs, &work.path),
        vec!["G.txt", "X", "f.txt", "renamed.txt"]
    );
}

/// **Exclusive creation (#2627)**: `create_file` onto the existing "original" gives
/// `AlreadyExists`, the content does not change, and the `(1)` that the server automatically
/// renamed does not remain either. A new name succeeds.
#[test]
#[ignore]
fn live_exclusive_create_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "excl");
    let w = writable(&fs);
    assert!(w.supports_exclusive_create());

    let path = work.join("e.txt");
    write_file(&fs, &path, b"original", true);
    let err = w
        .create_file(&work.path, "e.txt", None)
        .expect_err("an existing name");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    assert_eq!(
        read_file(&fs, &path),
        b"original",
        "the existing content is unchanged"
    );
    assert_eq!(
        names(&fs, &work.path),
        vec!["e.txt"],
        "the automatically renamed `(1)` does not remain"
    );

    let created = w
        .create_file(&work.path, "fresh.txt", None)
        .expect("a new name succeeds");
    assert!(fs.exists(&created));
    assert_eq!(names(&fs, &work.path), vec!["e.txt", "fresh.txt"]);
}

// ─── Copy and move ────────────────────────────────────────────────────

/// Conflict resolution: no conflict / Skip / KeepBoth / overwrite (file) / overwrite (folder).
#[test]
#[ignore]
fn live_copy_resolves_conflicts() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "conflicts");
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");
    write_file(&fs, &src.join("x.txt"), b"new content", true);

    // No conflict.
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"new content");
    assert_eq!(names(&fs, &dst), vec!["x.txt"]);

    // Skip: the existing item is kept and no alias is added.
    write_file(&fs, &dst.join("x.txt"), b"existing", true);
    copy(&fs, &[src.join("x.txt")], None, &dst, OverwriteChoice::Skip).expect("skip");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"existing");
    assert_eq!(names(&fs, &dst), vec!["x.txt"]);

    // KeepBoth: both remain.
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::KeepBoth,
    )
    .expect("keep both");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"existing");
    let after_keep = names(&fs, &dst);
    assert_eq!(after_keep.len(), 2, "both remain: {after_keep:?}");
    let kept = after_keep.iter().find(|n| *n != "x.txt").unwrap();
    assert_eq!(read_file(&fs, &dst.join(kept)), b"new content");

    // Overwrite (file): the content becomes the newer one and no `x (1)` remains.
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect("overwrite");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"new content");
    assert_eq!(
        names(&fs, &dst),
        after_keep,
        "no landed item such as `x (1)` remains after the overwrite"
    );

    // Overwrite (folder): unsupported. Nothing is broken.
    let sub_src = work.mkdir("sub_src");
    write_file(&fs, &sub_src.join("in.txt"), b"in", true);
    let sub_dst = mkdir(&fs, &dst, "sub_src");
    write_file(&fs, &sub_dst.join("keep.txt"), b"keep", true);
    let err = copy(
        &fs,
        std::slice::from_ref(&sub_src),
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect_err("overwriting a folder is unsupported");
    assert!(
        matches!(err, AppError::OverwriteUnsupported(_)),
        "got {err:?}"
    );
    assert_eq!(read_file(&fs, &sub_dst.join("keep.txt")), b"keep");
    assert_eq!(names(&fs, &sub_dst), vec!["keep.txt"]);

    // Existence check of the source: a nonexistent source gives an error instead of pretending to
    // succeed.
    let err = copy(
        &fs,
        &[src.join("nope.txt")],
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect_err("a nonexistent source");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// A move across libraries (together with the folder). It disappears from the source.
#[test]
#[ignore]
fn live_move_across_libraries() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work1 = WorkDir::create(&fs, &config.repo, "mv-src");
    let work2 = WorkDir::create(&fs, &config.repo2, "mv-dst");

    let tree = work1.mkdir("tree");
    let nested = mkdir(&fs, &tree, "nested");
    write_file(&fs, &tree.join("top.txt"), b"top", true);
    write_file(&fs, &nested.join("deep.txt"), b"deep", false);
    write_file(&fs, &work1.join("single.txt"), b"single", true);

    mv(
        &fs,
        &[tree.clone(), work1.join("single.txt")],
        None,
        &work2.path,
        OverwriteChoice::Cancel,
    )
    .expect("move_items");

    assert!(!fs.exists(&tree), "it disappears from the source");
    assert!(!fs.exists(&work1.join("single.txt")));
    assert_eq!(read_file(&fs, &work2.join("tree/top.txt")), b"top");
    assert_eq!(read_file(&fs, &work2.join("tree/nested/deep.txt")), b"deep");
    assert_eq!(read_file(&fs, &work2.join("single.txt")), b"single");
    assert_eq!(names(&fs, &work2.path), vec!["single.txt", "tree"]);

    // A copy across libraries also leaves the source.
    copy(
        &fs,
        &[work2.join("tree")],
        None,
        &work1.path,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert!(
        fs.exists(&work2.join("tree/top.txt")),
        "a copy leaves the source"
    );
    assert_eq!(read_file(&fs, &work1.join("tree/nested/deep.txt")), b"deep");
}

/// An overwriting move within the same parent folder (a move to another name through
/// `dest_names`). The source is replaced by the destination's content and no needless item with a
/// `(1)` name remains.
#[test]
#[ignore]
fn live_same_parent_overwrite_move() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "mv-same-parent");
    write_file(&fs, &work.join("a.txt"), b"new", true);
    write_file(&fs, &work.join("b.txt"), b"old", true);

    mv(
        &fs,
        &[work.join("a.txt")],
        Some(&[Some("b.txt".to_string())]),
        &work.path,
        OverwriteChoice::Overwrite,
    )
    .expect("overwriting move within the same parent");

    assert_eq!(names(&fs, &work.path), vec!["b.txt"]);
    assert_eq!(read_file(&fs, &work.join("b.txt")), b"new");
}

/// A copy / move onto itself or into its own subtree is rejected before any API is called, and
/// nothing is added.
#[test]
#[ignore]
fn live_copy_into_self_is_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "self");
    let tree = work.mkdir("tree");
    let inner = mkdir(&fs, &tree, "inner");
    write_file(&fs, &tree.join("a.txt"), b"a", true);

    for (label, dest) in [("itself", tree.clone()), ("subtree", inner.clone())] {
        let err = copy(
            &fs,
            std::slice::from_ref(&tree),
            None,
            &dest,
            OverwriteChoice::KeepBoth,
        )
        .expect_err(label);
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "copy {label}: {err:?}"
        );
        let err = mv(
            &fs,
            std::slice::from_ref(&tree),
            None,
            &dest,
            OverwriteChoice::KeepBoth,
        )
        .expect_err(label);
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "move {label}: {err:?}"
        );
    }
    assert_eq!(names(&fs, &work.path), vec!["tree"]);
    assert_eq!(names(&fs, &tree), vec!["a.txt", "inner"]);
    assert!(
        names(&fs, &inner).is_empty(),
        "nothing multiplied in the subtree"
    );
}

/// `dest_names` (the equivalent of a centralized copy). A copy to another folder under another
/// name, and **a copy / move under another name within the same parent**.
#[test]
#[ignore]
fn live_copy_with_dest_name() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "destname");
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");
    write_file(&fs, &src.join("a.txt"), b"a-content", true);
    write_file(&fs, &src.join("b.txt"), b"b-content", true);
    let folder = mkdir(&fs, &src, "dir");
    write_file(&fs, &folder.join("in.txt"), b"in", true);

    // A copy to another folder under another name (a file and a folder).
    let dn = |s: &str| Some(s.to_string());
    copy(
        &fs,
        &[src.join("a.txt"), folder.clone()],
        Some(&[dn("a-copy.txt"), dn("dir-copy")]),
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("copy with dest_names");
    assert_eq!(read_file(&fs, &dst.join("a-copy.txt")), b"a-content");
    assert_eq!(read_file(&fs, &dst.join("dir-copy/in.txt")), b"in");
    assert_eq!(names(&fs, &dst), vec!["a-copy.txt", "dir-copy"]);
    assert!(fs.exists(&src.join("a.txt")), "a copy leaves the source");

    // A copy under another name within the same parent folder (the server lands it as `a (1).txt`
    // → it is renamed).
    copy(
        &fs,
        &[src.join("a.txt")],
        Some(&[dn("a-twin.txt")]),
        &src,
        OverwriteChoice::Cancel,
    )
    .expect("copy under another name within the same parent");
    assert_eq!(read_file(&fs, &src.join("a-twin.txt")), b"a-content");
    assert_eq!(
        names(&fs, &src),
        vec!["a-twin.txt", "a.txt", "b.txt", "dir"],
        "the `a (1).txt` used for the landing does not remain"
    );

    // A move to another name through dest_names within the same parent folder (the equivalent of a
    // rename).
    let result = mv(
        &fs,
        &[src.join("b.txt")],
        Some(&[dn("b-moved.txt")]),
        &src,
        OverwriteChoice::Cancel,
    );
    eprintln!("dest_names move within the same parent: {result:?}");
    eprintln!("  src after the move: {:?}", names(&fs, &src));
    result.expect("dest_names move within the same parent");
    assert!(
        !fs.exists(&src.join("b.txt")),
        "the original name disappears"
    );
    assert_eq!(read_file(&fs, &src.join("b-moved.txt")), b"b-content");
    assert_eq!(
        names(&fs, &src),
        vec!["a-twin.txt", "a.txt", "b-moved.txt", "dir"]
    );
}

// ─── Delete and library-level operations ──────────────────────────────

/// Deleting a file and a folder (with contents). Something that does not exist gives an error
/// instead of pretending to succeed.
#[test]
#[ignore]
fn live_deletes_files_and_folders() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "delete");
    let w = writable(&fs);

    let tree = work.mkdir("tree");
    let sub = mkdir(&fs, &tree, "sub");
    write_file(&fs, &tree.join("a.txt"), b"a", true);
    write_file(&fs, &sub.join("b.txt"), b"b", true);
    write_file(&fs, &work.join("single.txt"), b"s", true);

    w.delete_items(
        &[work.join("single.txt"), tree.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("delete_items");
    assert!(!fs.exists(&work.join("single.txt")));
    assert!(!fs.exists(&tree), "it disappears together with the folder");
    assert!(!fs.exists(&sub.join("b.txt")), "the subtree disappears too");
    assert!(names(&fs, &work.path).is_empty());

    // It can be created again under the same name (the name is free even if it remains in the
    // trash).
    mkdir(&fs, &work.path, "tree");
    assert_eq!(
        names(&fs, &work.path),
        vec!["tree"],
        "it does not become `tree (1)`"
    );

    let err = w
        .delete_items(&[work.join("missing.txt")], None, None, None, None)
        .expect_err("deleting something that does not exist");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// Library-level creation, deletion, renaming and a transfer to the root stop with an error whose
/// reason is clear, and nothing changes.
#[test]
#[ignore]
fn live_library_level_operations_are_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let w = writable(&fs);
    let before = names(&fs, Path::new("/"));
    let repo_path = PathBuf::from(format!("/{}", config.repo));

    let check = |label: &str, err: AppError| {
        let text = err.to_string();
        eprintln!("{label}: {text}");
        assert!(
            text.to_lowercase().contains("librar"),
            "{label}: the reason is clear: {text}"
        );
    };
    check(
        "create_dir at root",
        w.create_dir(Path::new("/"), "nextfiler-live-lib", None)
            .expect_err("creation at the root"),
    );
    check(
        "create_file at root",
        w.create_file(Path::new("/"), "x.txt", None)
            .expect_err("file creation at the root"),
    );
    check(
        "delete library",
        w.delete_items(std::slice::from_ref(&repo_path), None, None, None, None)
            .expect_err("deleting a library"),
    );
    check(
        "rename library",
        w.rename(&repo_path, "renamed-lib", None)
            .expect_err("renaming a library"),
    );
    let work = WorkDir::create(&fs, &config.repo, "libops");
    write_file(&fs, &work.join("f.txt"), b"f", true);
    check(
        "copy into root",
        copy(
            &fs,
            &[work.join("f.txt")],
            None,
            Path::new("/"),
            OverwriteChoice::Cancel,
        )
        .expect_err("copy to the root"),
    );
    check(
        "move into root",
        mv(
            &fs,
            &[work.join("f.txt")],
            None,
            Path::new("/"),
            OverwriteChoice::Cancel,
        )
        .expect_err("move to the root"),
    );
    check(
        "copy a library",
        copy(
            &fs,
            std::slice::from_ref(&repo_path),
            None,
            &work.path,
            OverwriteChoice::Cancel,
        )
        .expect_err("copying the library itself"),
    );
    assert!(fs.exists(&work.join("f.txt")));
    assert_eq!(
        names(&fs, Path::new("/")),
        before,
        "the library list is unchanged"
    );
}

// ─── Preparation for GUI verification ─────────────────────────────────

/// Registers a connection profile and an API token **to the real storage locations** (for GUI
/// verification).
///
/// The connection dialog contains self-drawn controls and synthetic key input does not reach it, so
/// verification that opens `seafilehttp://` from the GUI needs an already registered connection.
/// Run this test and then start the app with `seafilehttp://USER@host:port/`.
///
/// **Unlike the other tests, it writes to the real data area** (the profile JSON and the DPAPI
/// token), so exclude it from a normal bulk run with `--skip live_register_connection_for_gui` and
/// run it alone with `--exact`. It runs only when the environment variables are all present.
#[test]
#[ignore]
fn live_register_connection_for_gui() {
    let config = live_or_skip!();
    let connections = SeafileConnections::new();
    let token = config.token();
    connections
        .probe_auth(&config.host, config.port, config.secure, &token)
        .expect("probe_auth (advance verification of the token)");
    let profile = endpoint_profile(&config.host, config.port, &config.user, config.secure);
    connections
        .register(
            &profile,
            Credential::ApiToken {
                username: config.user.clone(),
                token,
            },
            true,
        )
        .expect("register");

    // Right after registration it can be resolved through a route that bypasses the cache (another
    // instance), i.e. the profile JSON and the DPAPI token have actually been persisted.
    let fresh = SeafileConnections::new();
    let fs = fresh
        .resolve(&config.host, config.port, &config.user, config.secure)
        .expect("it can be resolved from the saved profile / token");
    let libraries = collect_directory(fs.as_ref(), Path::new("/")).expect("list_directory");
    assert!(
        libraries
            .iter()
            .any(|l| l.path == Path::new(&format!("/{}", config.repo))),
        "the library list can be obtained with the restored connection: {:?}",
        libraries.iter().map(|l| &l.name).collect::<Vec<_>>()
    );
    eprintln!(
        "registered: seafile{}://{}@{}:{}/",
        if config.secure { "" } else { "http" },
        config.user,
        config.host,
        config.port
    );
}
