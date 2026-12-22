//! Live verification against a real WebDAV server (#870, `#[ignore]`, not run in CI).
//!
//! It verifies the end-to-end flow through the [`WebDavConnections`] holder (profile / credential
//! registration → lazy connection → enumeration → creation → upload → download → server-side
//! COPY/MOVE → deletion).
//!
//! # Unlike the FTP live tests, the destination is given by environment variables
//!
//! FTP (#871) points directly at the public test server `test.rebex.net`, but for WebDAV there is
//! no equally stable, writable public server (each is read-only, shut down, or requires
//! signing up). So as not to tie the tests to the availability of a third-party server, the
//! destination is given by environment variables:
//!
//! ```text
//! set NEXTFILER_WEBDAV_HOST=cloud.example.com
//! set NEXTFILER_WEBDAV_PORT=443            # optional (default 443 / 80 for plain text)
//! set NEXTFILER_WEBDAV_PATH=/remote.php/dav/files/alice   # optional (default /)
//! set NEXTFILER_WEBDAV_USER=alice          # when omitted, connects without authentication
//! set NEXTFILER_WEBDAV_PASS=app-password
//! set NEXTFILER_WEBDAV_PLAIN=1             # when specified, webdav:// (plain HTTP)
//! set NEXTFILER_WEBDAV_EXPECT_DIGEST=1     # when specified, switching to Digest is required (#961)
//! cargo test --lib webdav_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! If the environment variables are not set, **a test exits successfully without verifying
//! anything** (so that running everything with `--ignored` does not fail on the machine of a
//! developer who has not set them). The tests that write create a temporary directory under
//! `NEXTFILER_WEBDAV_PATH` and delete it at the end.
//!
//! # Verified servers (last confirmed 2026-07-23, including the 7th test of #960)
//!
//! | Server | Configuration | Result |
//! |---|---|---|
//! | wsgidav 4.3.5 | Plain HTTP (`webdav://localhost:8080/`) | 7/7 passed |
//! | wsgidav 4.3.5 | HTTPS, self-signed (`davs://localhost:8443/`, certificate TOFU route) | 7/7 passed |
//! | Nextcloud 33.0.6 | Plain HTTP, base path `/remote.php/dav/files/alice/...` | 7/7 passed |
//! | wsgidav 4.3.5 | Plain HTTP, **Digest only** (`accept_basic: false`, port 8082) | 7/7 passed |
//! | wsgidav 4.3.5 | HTTPS self-signed, **Digest only** (port 8444, together with certificate TOFU) | 7/7 passed |
//!
//! The creation time (#1748) was measured on 2 servers on 2026-08-18. Adding `DAV:creationdate` to
//! the PROPFIND request does not break the listing, and the 9 live tests in the table above still
//! pass as they are.
//!
//! | Server | Result |
//! |---|---|
//! | wsgidav 4.3.5 (plain 8080) | 10/10 return a value, **of which 2 are a time different from the update time** (files whose update time alone was moved afterwards) |
//! | Nextcloud 33 (plain 8081, `/remote.php/dav/files/alice`) | 6 files have real times. **The 4 collections return the Unix epoch as the value** |
//!
//! **The Nextcloud epoch is a sentinel**: it has no creation time for a collection but still
//! returns `creationdate` itself. Taken as it is, every folder row in the listing would be
//! displayed as "1970/01/01", so `parse_creation_date` throws it away and makes it `None` (the
//! measurement after the fix is 6/10).
//!
//! In wsgidav's response, the `getcontentlength` of a collection comes back in a 404 propstat
//! within the same `<response>` — i.e. the route of "a property that was requested but cannot be
//! supplied" is also actually exercised there.
//!
//! The 2 Digest rows are "servers that accept no Basic at all", and confirm that it passes through
//! enumeration, a 1 MiB streaming round trip, server-side COPY/MOVE and even conflict resolution
//! (#961). The challenge is `Digest realm="/", nonce="...", algorithm=MD5, qop="auth"`.
//!
//! On all 5 configurations it was confirmed that, after the `PROPFIND` for the kind check was
//! abolished (#960), COPY / MOVE / rename / recursive DELETE of a collection are handled correctly
//! including everything under it. In wsgidav's access log, `COPY` / `MOVE` / `DELETE` arrived as
//! single requests with no preceding `PROPFIND`, and the server interpreted them as
//! `depth=infinity` although `Depth` was not sent.
//!
//! As a point specific to a production server, it was confirmed that listing, round trips and
//! conflict resolution pass even with Nextcloud's **deep base path**
//! (`/remote.php/dav/files/<user>`). The percent-encoding round trip was verified on all 3 servers
//! with `plus+sign.txt` (`+`), `special #hash & ampersand.txt` (`%23` / `%26`), `spaces in name`
//! (`%20`) and `日本語フォルダー` (non-ASCII), deliberately placed directly under the share.

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
use crate::infrastructure::webdav_filesystem::client::WebDavClient;
use crate::infrastructure::webdav_filesystem::connections::WebDavConnections;
use crate::infrastructure::webdav_filesystem::repository::WebDavConnectionRepository;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Splits a full path into `(parent, name)` and calls [`WritableFileSystem::create_dir`] (#1855).
///
/// WebDAV is path-based, so it reads better when a test can write "the place to create" as a full
/// path. The splitting is done in this one place.
fn mkdir(writable: &dyn WritableFileSystem, path: &Path) -> Result<PathBuf, AppError> {
    let parent = path.parent().expect("a path with a parent");
    let name = path
        .file_name()
        .expect("a path with a name")
        .to_string_lossy();
    writable.create_dir(parent, &name, None)
}

/// The connection settings read from the environment variables.
struct LiveConfig {
    host: String,
    port: u16,
    base_path: String,
    user: String,
    credential: Option<Credential>,
    secure: bool,
}

/// Reads the environment variables. `None` if `NEXTFILER_WEBDAV_HOST` is not set (the test is
/// treated as skipped).
fn live_config() -> Option<LiveConfig> {
    let host = std::env::var("NEXTFILER_WEBDAV_HOST").ok()?;
    if host.trim().is_empty() {
        return None;
    }
    let secure = std::env::var("NEXTFILER_WEBDAV_PLAIN").is_err();
    let port = std::env::var("NEXTFILER_WEBDAV_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(if secure { 443 } else { 80 });
    let base_path = std::env::var("NEXTFILER_WEBDAV_PATH").unwrap_or_else(|_| "/".to_string());
    let user = std::env::var("NEXTFILER_WEBDAV_USER").unwrap_or_default();
    let credential = if user.is_empty() {
        None
    } else {
        Some(Credential::UsernamePassword {
            username: user.clone(),
            domain: None,
            password: std::env::var("NEXTFILER_WEBDAV_PASS").unwrap_or_default(),
        })
    };
    Some(LiveConfig {
        host,
        port,
        base_path,
        user,
        credential,
        secure,
    })
}

/// A holder at temporary paths (so the real data directory is not polluted).
fn temp_holder() -> (tempfile::TempDir, WebDavConnections) {
    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("webdav_trusted_certs.json"),
    ));
    let repo = WebDavConnectionRepository::with_profile_path(dir.path().join("webdav.json"));
    (dir, WebDavConnections::with_parts(trusted, repo))
}

/// Reads the settings and returns an FS that has gone through TOFU acceptance (HTTPS only).
/// `None` if not set.
fn connect() -> Option<(tempfile::TempDir, Arc<dyn FileSystem>, String)> {
    let cfg = live_config()?;
    let (dir, holder) = temp_holder();

    // HTTPS is a first connection, so the result of the TOFU probe is unconditionally registered
    // as trusted (for live verification).
    if cfg.secure {
        let captured = holder
            .probe_cert(&cfg.host, cfg.port)
            .expect("probe server certificate");
        // Prints the captured fingerprint. It is for matching against the value noted on the server
        // side (`openssl x509 -fingerprint -sha256`, etc.) to visually confirm that the
        // implementation's computed result is correct. This implementation's notation is
        // `SHA256:` + uppercase hexadecimal (no colons).
        eprintln!(
            "captured server certificate: {} (status: {:?})",
            captured.fingerprint, captured.status
        );
        holder
            .trust_cert(&cfg.host, cfg.port, &captured.fingerprint)
            .expect("trust server certificate");
    }

    let fs = holder
        .register(
            &cfg.host,
            cfg.port,
            &cfg.user,
            cfg.secure,
            cfg.credential,
            false,
        )
        .expect("register webdav endpoint");
    Some((dir, fs, cfg.base_path))
}

/// The creation time (#1748) can be obtained from a real server's PROPFIND.
///
/// **`DAV:creationdate` is an optional property of RFC 4918**, so on a server that supports it the
/// value is filled in, and on a server that does not it is `None` (both are normal). What we want
/// to confirm here is **that the listing itself does not break because of adding it to the
/// request** — together it also checks that the size, the update time and the kind are still
/// obtained as before. When a value is filled in, it also checks that it is resolved separately
/// from the update time.
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_list_reports_creation_date_without_breaking_the_listing() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    assert!(!items.is_empty(), "the listing must not be empty");

    let mut with_created = 0usize;
    let mut differing = 0usize;
    for item in &items {
        eprintln!(
            "  {} {} created={:?} modified={:?}",
            if item.is_dir() { "[D]" } else { "[F]" },
            item.name,
            item.created,
            item.last_modified
        );
        if item.created.is_some() {
            with_created += 1;
            if item.created != item.last_modified {
                differing += 1;
            }
        }
    }

    // The update time was already obtained before creationdate was added. If this is empty, the
    // interpretation of the response broke because the request was extended.
    assert!(
        items.iter().any(|i| i.last_modified.is_some()),
        "the update time should still be obtained as before"
    );
    eprintln!(
        "creationdate: {}/{} items carry a value ({} differ from last_modified)",
        with_created,
        items.len(),
        differing
    );
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_list_base_path() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    eprintln!("listed {} items under {base}", items.len());
    for item in items.iter().take(20) {
        eprintln!(
            "  {} {} ({} bytes)",
            if item.is_dir() { "[D]" } else { "[F]" },
            item.name,
            item.size
        );
    }
    // The listing is arranged folders first, then by name.
    let dirs_then_files: Vec<bool> = items.iter().map(|i| i.is_dir()).collect();
    let first_file = dirs_then_files.iter().position(|d| !d);
    if let Some(idx) = first_file {
        assert!(
            dirs_then_files[idx..].iter().all(|d| !d),
            "it should be arranged folders first"
        );
    }
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_roundtrip_create_upload_copy_move_delete() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    // Creates a working directory that does not collide (the process ID is mixed in).
    let work = format!(
        "{}/nextfiler-live-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    // Nothing is left on the server even on a panic route (the explicit deletion at the end is left
    // to the guard).
    let _guard = WorkDirGuard::create(&fs, work_path.clone());
    assert!(fs.exists(&work_path), "the created collection must exist");

    // Upload (the streaming route of PUT).
    let payload = b"nextfiler webdav live test payload";
    let file_path = PathBuf::from(format!("{work}/hello.txt"));
    {
        let mut writer = writable
            .open_write(&file_path, Some(payload.len() as u64), None, None)
            .expect("open_write");
        writer.write_all(payload).expect("write payload");
        // flush checks the server response (the contract is that an error surfaces here).
        writer.flush().expect("flush commits the upload");
    }

    // The metadata can be obtained.
    let item = fs.get_item(&file_path).expect("stat uploaded file");
    assert_eq!(item.size, payload.len() as u64, "the size must match");
    assert!(!item.is_dir());

    // Download and confirm that the content matches.
    let mut buf = Vec::new();
    fs.open_read(&file_path)
        .expect("open_read")
        .read_to_end(&mut buf)
        .expect("read body");
    assert_eq!(buf, payload, "it must match the uploaded content");

    // Server-side COPY (the route of supports_native_transfer = true).
    assert!(
        writable.supports_native_transfer(),
        "WebDAV has server-side COPY/MOVE"
    );
    let copy_dir = PathBuf::from(format!("{work}/copied"));
    mkdir(writable, &copy_dir).expect("MKCOL copy dir");
    let delegate = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&delegate, false);
    writable
        .copy_items(
            std::slice::from_ref(&file_path),
            None,
            None,
            &copy_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side COPY");
    let copied = PathBuf::from(format!("{work}/copied/hello.txt"));
    assert!(
        fs.exists(&copied),
        "the copy destination must exist after COPY"
    );
    assert!(
        fs.exists(&file_path),
        "the copy source must remain after COPY"
    );

    // Rename (using MOVE within the same directory).
    writable
        .rename(&file_path, "renamed.txt", None)
        .expect("MOVE rename");
    let renamed = PathBuf::from(format!("{work}/renamed.txt"));
    assert!(fs.exists(&renamed), "it must exist under the new name");
    assert!(!fs.exists(&file_path), "the old name must be gone");

    // The cleanup is done by the Drop of `WorkDirGuard` (a recursive DELETE of the collection).
    // The deletion itself is explicitly checked once here.
    writable
        .delete_items(std::slice::from_ref(&work_path), None, None, None, None)
        .expect("DELETE work dir");
    assert!(!fs.exists(&work_path), "it must not exist after deletion");
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_collection_copy_move_keeps_children() {
    // Confirms on a real server that **everything under it comes along** with a COPY / MOVE of a
    // collection (#960).
    //
    // Checking in advance whether the target is a collection was dropped, and `Depth` is not sent,
    // leaving it to the default (infinity) of RFC 4918 §9.8.3 / §9.9.2. If this regresses to
    // `Depth: 0`, it becomes a silent miss in which **the server returns 201 but an empty
    // directory is created**. A mock can only see "the header that was sent", so it is caught only
    // by a real server.
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    let work = format!(
        "{}/nextfiler-tree-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    // Prepare work/tree/leaf.txt and the receivers for the copy and the move.
    let tree = PathBuf::from(format!("{work}/tree"));
    mkdir(writable, &tree).expect("MKCOL tree");
    let leaf = PathBuf::from(format!("{work}/tree/leaf.txt"));
    {
        let payload = b"leaf";
        let mut writer = writable
            .open_write(&leaf, Some(payload.len() as u64), None, None)
            .expect("open_write leaf");
        writer.write_all(payload).expect("write leaf");
        writer.flush().expect("flush leaf");
    }
    let copy_dest = PathBuf::from(format!("{work}/copy-dest"));
    mkdir(writable, &copy_dest).expect("MKCOL copy-dest");
    let move_dest = PathBuf::from(format!("{work}/move-dest"));
    mkdir(writable, &move_dest).expect("MKCOL move-dest");

    let delegate = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&delegate, false);

    // COPY: it is duplicated together with everything under it (the copy source also remains).
    writable
        .copy_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &copy_dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side COPY of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!("{work}/copy-dest/tree/leaf.txt"))),
        "a COPY of a collection must duplicate everything under it (detects a Depth miss)"
    );
    assert!(
        fs.exists(&leaf),
        "what is under the copy source must remain after COPY"
    );

    // MOVE: it moves together with everything under it, and the original is gone.
    writable
        .move_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &move_dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side MOVE of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!("{work}/move-dest/tree/leaf.txt"))),
        "a MOVE of a collection must move everything under it"
    );
    assert!(!fs.exists(&tree), "the move source must be gone after MOVE");

    // Rename (a MOVE of a collection).
    let moved = PathBuf::from(format!("{work}/move-dest/tree"));
    writable
        .rename(&moved, "renamed-tree", None)
        .expect("MOVE rename of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!(
            "{work}/move-dest/renamed-tree/leaf.txt"
        ))),
        "everything under it must come along after the rename too"
    );

    // Deletion (a recursive DELETE of a collection).
    writable
        .delete_items(std::slice::from_ref(&move_dest), None, None, None, None)
        .expect("DELETE collection");
    assert!(!fs.exists(&move_dest), "it must not exist after deletion");
}

/// A `JobUiDelegate` that only returns the given choice (to check the branches of conflict
/// resolution on a real server).
struct StubUi(crate::domain::job_ui::OverwriteChoice);

impl crate::domain::job_ui::JobUiDelegate for StubUi {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> crate::domain::job_ui::OverwriteChoice {
        self.0
    }
}

/// An RAII guard that always cleans up the working directory when the test ends.
///
/// Each test deletes it explicitly at the end, but if an `assert!` in the middle fails, it unwinds
/// there and `nextfiler-*` is left on the real server. The live tests are run repeatedly against
/// the same server, so debris would pile up with every failure. With `Drop`, it is cleaned up even
/// on a panic route.
///
/// It is cleanup, so a failure is not propagated and is only kept to a warning log (the test
/// result is not overwritten by a cleanup failure).
struct WorkDirGuard {
    fs: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl WorkDirGuard {
    /// Creates the working directory and returns a guard with the cleanup reserved.
    fn create(fs: &Arc<dyn FileSystem>, path: PathBuf) -> Self {
        mkdir(fs.as_writable().expect("webdav is writable"), &path)
            .unwrap_or_else(|e| panic!("MKCOL {}: {e}", path.display()));
        Self {
            fs: fs.clone(),
            path,
        }
    }
}

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable()
            && let Err(e) = w.delete_items(std::slice::from_ref(&self.path), None, None, None, None)
        {
            log::warn!(
                "failed to clean up live test dir {}: {e}",
                self.path.display()
            );
            eprintln!("  (cleanup failed for {}: {e})", self.path.display());
        }
    }
}

/// A small helper that reads out a whole file.
fn read_all(fs: &dyn FileSystem, path: &Path) -> Vec<u8> {
    let mut buf = Vec::new();
    fs.open_read(path)
        .unwrap_or_else(|e| panic!("open_read {}: {e}", path.display()))
        .read_to_end(&mut buf)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    buf
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_existing_entries_are_addressable() {
    // Confirms that the items that appeared in the listing can actually be "looked up". If the
    // percent-encoding round trip (`encode_path` → server → `href_to_server_path`) is broken, it
    // surfaces in the form that the listing appears but stat / download / enumeration get a 404.
    //
    // The real data on the server is used as it is (names are not hard-coded). If names containing
    // spaces, multibyte characters, `+`, `#` or `&` are placed there, they automatically become
    // verification targets.
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    assert!(
        !items.is_empty(),
        "there is nothing to verify (please place something on the server)"
    );

    for item in &items {
        // The temporary working directories that other live tests create (`nextfiler-live-*` /
        // `nextfiler-conflict-*`) are excluded. By default they run in parallel within the same
        // process, so the other test may delete one right after it was enumerated and this would
        // fail with a 404 (a flake).
        if item.name.starts_with("nextfiler-") {
            continue;
        }
        if item.is_dir() {
            // PROPFIND must work even for directory names containing spaces or multibyte
            // characters.
            let children = collect_directory(fs.as_ref(), &item.path)
                .unwrap_or_else(|e| panic!("list dir {:?}: {e}", item.name));
            eprintln!("  [D] {} -> {} children", item.name, children.len());
        } else {
            // stat and the download must agree (that names containing `+` or `#` are not broken).
            let stat = fs
                .get_item(&item.path)
                .unwrap_or_else(|e| panic!("stat file {:?}: {e}", item.name));
            assert_eq!(
                stat.size, item.size,
                "{:?}: the size differs between the listing and stat",
                item.name
            );
            let body = read_all(fs.as_ref(), &item.path);
            assert_eq!(
                body.len() as u64,
                item.size,
                "{:?}: the number of downloaded bytes does not match the size",
                item.name
            );
            eprintln!("  [F] {} -> {} bytes OK", item.name, body.len());
        }
    }
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_copy_conflict_respects_skip_and_overwrite() {
    // Confirms the conflict resolution of server-side COPY on a real server. Because
    // `supports_native_transfer = true`, this route is the main route for a copy within the same
    // server (the common layer's streaming is not used).
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    let work = format!(
        "{}/nextfiler-conflict-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    // src/a.txt = "SOURCE", dst/a.txt = "ORIGINAL" (creates a conflict).
    let src_dir = PathBuf::from(format!("{work}/src"));
    let dst_dir = PathBuf::from(format!("{work}/dst"));
    mkdir(writable, &src_dir).expect("MKCOL src");
    mkdir(writable, &dst_dir).expect("MKCOL dst");

    let put = |path: &Path, body: &[u8]| {
        let mut w = writable
            .open_write(path, Some(body.len() as u64), None, None)
            .expect("open_write");
        w.write_all(body).expect("write");
        w.flush().expect("flush");
    };
    let src_file = PathBuf::from(format!("{work}/src/a.txt"));
    let dst_file = PathBuf::from(format!("{work}/dst/a.txt"));
    put(&src_file, b"SOURCE");
    put(&dst_file, b"ORIGINAL");

    // Skip: the destination must remain as it was (a regression guard against overwriting without
    // confirmation).
    {
        let ui = StubUi(OverwriteChoice::Skip);
        let mut conflict = ConflictResolver::new(&ui, false);
        writable
            .copy_items(
                std::slice::from_ref(&src_file),
                None,
                None,
                &dst_dir,
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("copy_items (skip) should not error");
        assert_eq!(
            read_all(fs.as_ref(), &dst_file),
            b"ORIGINAL".to_vec(),
            "the destination was overwritten although Skip was chosen"
        );
    }

    // Overwrite: the destination is replaced (Overwrite: T is accepted by the server).
    {
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        writable
            .copy_items(
                std::slice::from_ref(&src_file),
                None,
                None,
                &dst_dir,
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("copy_items (overwrite)");
        assert_eq!(
            read_all(fs.as_ref(), &dst_file),
            b"SOURCE".to_vec(),
            "the destination was not replaced although Overwrite was chosen"
        );
    }

    // The cleanup is left to the Drop of `WorkDirGuard`.
}

/// "Overwrite" with a folder on either side keeps what is at the destination (#3423), for COPY and
/// MOVE. Without the check, wsgidav deleted the existing item in all six cases.
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_overwrite_with_a_folder_keeps_the_existing_item() {
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");
    let work = format!(
        "{}/nextfiler-kind-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let _guard = WorkDirGuard::create(&fs, PathBuf::from(&work));
    // A folder `at` holding `in.txt`, or a file `at`, with `body`. Returns the file.
    let place = |at: String, is_dir: bool, body: &[u8]| {
        let file = if is_dir {
            mkdir(writable, Path::new(&at)).expect("MKCOL");
            PathBuf::from(format!("{at}/in.txt"))
        } else {
            PathBuf::from(at)
        };
        let mut w = writable
            .open_write(&file, Some(body.len() as u64), None, None)
            .expect("open_write");
        w.write_all(body).expect("write");
        w.flush().expect("flush");
        file
    };

    for (n, (is_move, source_is_dir, dest_is_dir)) in [false, true]
        .into_iter()
        .flat_map(|m| [(m, true, false), (m, false, true), (m, true, true)])
        .enumerate()
    {
        let case = format!("move={is_move} {source_is_dir} {dest_is_dir}");
        let root = format!("{work}/{n}");
        for dir in [root.clone(), format!("{root}/src"), format!("{root}/dst")] {
            mkdir(writable, Path::new(&dir)).expect("MKCOL");
        }
        let source = place(format!("{root}/src/x"), source_is_dir, b"SOURCE");
        let existing = place(format!("{root}/dst/x"), dest_is_dir, b"ORIGINAL");
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        let srcs = [PathBuf::from(format!("{root}/src/x"))];
        let dest = PathBuf::from(format!("{root}/dst"));
        if is_move {
            writable.move_items(&srcs, None, None, &dest, None, &mut conflict, None, None)
        } else {
            writable.copy_items(&srcs, None, None, &dest, None, &mut conflict, None, None)
        }
        .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(read_all(fs.as_ref(), &existing), b"ORIGINAL", "{case}");
        assert_eq!(read_all(fs.as_ref(), &source), b"SOURCE", "{case}");
        assert_eq!(conflict.refused().len(), 1, "{case}");
    }
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_large_file_streaming_and_progress() {
    // Confirms "streaming that does not hold everything in memory" and "progress notification" with
    // a largish file. A round trip of small files alone cannot verify the parts that matter in real
    // use, such as the accumulation of progress at chunk boundaries and the server's acceptance of
    // `Content-Length`.
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    // --- 1) Download an existing largish file (binary/sample-1mb.bin, etc.) ---
    let binary_dir = PathBuf::from(format!("{}/binary", base.trim_end_matches('/')));
    if let Ok(children) = collect_directory(fs.as_ref(), &binary_dir) {
        for child in children.iter().filter(|c| !c.is_dir()) {
            let body = read_all(fs.as_ref(), &child.path);
            assert_eq!(
                body.len() as u64,
                child.size,
                "{:?}: the number of bytes of the streaming download does not match the size in the listing",
                child.name
            );
            eprintln!(
                "  downloaded {} -> {} bytes (streamed)",
                child.name,
                body.len()
            );
        }
    }

    // --- 2) Upload 1 MB with a progress callback ---
    let work = PathBuf::from(format!(
        "{}/nextfiler-stream-{}",
        base.trim_end_matches('/'),
        std::process::id()
    ));
    let _guard = WorkDirGuard::create(&fs, work.clone());

    const CHUNK: usize = 64 * 1024;
    const CHUNKS: usize = 16; // 1 MiB in total
    let total = (CHUNK * CHUNKS) as u64;
    let payload: Vec<u8> = (0..CHUNK * CHUNKS).map(|i| (i % 251) as u8).collect();

    let seen = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
    let sink = seen.clone();
    let target = work.join("sample-upload.bin");
    {
        let mut w = writable
            .open_write(
                &target,
                Some(total),
                Some(Arc::new(move |n: u64| sink.lock().unwrap().push(n))),
                None,
            )
            .expect("open_write");
        // Written in chunks, as the real transfer layer does (to see that progress is ticked).
        for chunk in payload.chunks(CHUNK) {
            w.write_all(chunk).expect("write chunk");
        }
        w.flush().expect("flush commits the upload");
    }

    let progress = seen.lock().unwrap().clone();
    eprintln!(
        "  upload progress ticks: {} (first={:?}, last={:?})",
        progress.len(),
        progress.first(),
        progress.last()
    );
    assert!(
        progress.len() >= 2,
        "progress should be notified for each chunk: {progress:?}"
    );
    assert!(
        progress.windows(2).all(|w| w[0] < w[1]),
        "progress should increase monotonically: {progress:?}"
    );
    assert_eq!(
        progress.last().copied(),
        Some(total),
        "the final progress should match the total number of bytes"
    );

    // --- 3) Round trip and confirm that the content is not corrupted ---
    let stat = fs.get_item(&target).expect("stat uploaded file");
    assert_eq!(stat.size, total, "the size on the server side must match");
    let downloaded = read_all(fs.as_ref(), &target);
    assert_eq!(
        downloaded.len() as u64,
        total,
        "the number of downloaded bytes"
    );
    assert_eq!(
        downloaded, payload,
        "the content must match (binary safety)"
    );

    // The cleanup is left to the Drop of `WorkDirGuard`.
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_digest_authentication_is_negotiated() {
    // Digest (#961) is **selected automatically following what the server presents**, so each of
    // the tests above passes as it is on both a Basic server and a Digest server. That is, "that it
    // connects to a server that demands Digest" cannot be known from the results above alone.
    // Here the learned result itself is examined, and which one was chosen is brought to the
    // surface.
    //
    // Not switching to Digest on a server that accepts Basic is **correct** behavior, so by default
    // it only reports the chosen method. When pointed at a Digest-only server, attach
    // `NEXTFILER_WEBDAV_EXPECT_DIGEST=1` to protect the switch with a failure.
    let Some(cfg) = live_config() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let Some(Credential::UsernamePassword { password, .. }) = cfg.credential.clone() else {
        eprintln!("NEXTFILER_WEBDAV_USER/PASS not set; skipping digest test");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("webdav_trusted_certs.json"),
    ));
    let build = |user: &str, password: Option<&str>, mode: CertMode| {
        WebDavClient::new(
            &cfg.host,
            cfg.port,
            cfg.secure,
            user,
            password,
            trusted.clone(),
            Duration::from_secs(20),
            Duration::from_secs(30),
            mode,
        )
        .expect("client builds without network access")
    };

    // For HTTPS, accept with TOFU and then make the real connection (the same procedure as
    // `connect()`).
    if cfg.secure {
        let probe = build("", None, CertMode::CaptureOnly);
        block_on_async(probe.probe_handshake())
            .expect("probe runtime")
            .expect("probe handshake");
        let captured = probe.captured_cert().expect("captured certificate");
        trusted
            .insert(&cfg.host, cfg.port, &captured.fingerprint)
            .expect("trust server certificate");
    }

    let client = build(&cfg.user, Some(&password), CertMode::Strict);
    // That the credentials pass succeeds in the same way with Basic and with Digest.
    block_on_async(client.validate_access(&cfg.base_path))
        .expect("validate runtime")
        .expect("PROPFIND with the configured credentials");
    let negotiated_digest = client.uses_digest();
    eprintln!(
        "negotiated authentication scheme against {}: {}",
        cfg.host,
        if negotiated_digest { "Digest" } else { "Basic" }
    );
    if std::env::var("NEXTFILER_WEBDAV_EXPECT_DIGEST").is_ok() {
        assert!(
            negotiated_digest,
            "this should be a server that demands Digest, but it did not receive 401 + WWW-Authenticate: Digest"
        );
    } else if !negotiated_digest {
        eprintln!("server accepts Basic; set NEXTFILER_WEBDAV_EXPECT_DIGEST=1 to require Digest");
        return;
    }

    // The nonce re-fetch before a transfer does no harm on a real server (it only sends `OPTIONS`,
    // so the target need not exist). Whether the PUT/GET after it passes is looked at by the other
    // live tests.
    let url = client.url_for(&format!("{}/nonexistent.bin", cfg.base_path), false);
    block_on_async(client.refresh_auth_for_transfer(&url)).expect("refresh runtime");
    assert!(
        client.uses_digest(),
        "it should still be Digest after the re-fetch"
    );
}

/// #1035: confirms that the choice of whether to issue the direct Office link (`document_url`)
/// follows the judgment table confirmed on a real machine, even against a real server.
///
/// With HTTPS, "whether the certificate can be verified by the Windows certificate store" is
/// decided during the handshake, and on top of it comes "whether credentials are needed" (Office
/// does not attempt authentication). The expected value is declared with an environment variable
/// (when omitted it only reports, so that it does not fail when pointed at an arbitrary server):
///
/// - `NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=1` — the direct link should be issued (for HTTPS, a
///   verifiable certificate + anonymous; for plain text, anonymous)
/// - `NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=0` — it should fall to the browser (a certificate
///   accepted only by TOFU, or a server that needs credentials)
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_platform_trust_gates_the_office_direct_link() {
    let Some(cfg) = live_config() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let Some((_d, fs, base)) = connect() else {
        return;
    };

    // Reproduces the premise itself that the enumeration runs before execution (i.e. the material
    // for the judgment is already gathered by the handshake). If this is skipped, it always falls
    // to the withholding side because there has been no handshake.
    collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");

    let web = fs
        .as_web_openable()
        .expect("webdav exposes the web-open capability");
    let sample = PathBuf::from(format!("{}/Book 1.xlsx", base.trim_end_matches('/')));
    let document = web.document_url(&sample);
    eprintln!(
        "document_url over {}://{}:{} ({}) => {:?}",
        if cfg.secure { "davs" } else { "webdav" },
        cfg.host,
        cfg.port,
        if cfg.credential.is_some() {
            "authenticated"
        } else {
            "anonymous"
        },
        document
    );
    assert!(
        web.browser_url(&sample).is_ok(),
        "the browser route remains regardless of the shape of the connection (so the user is not left with no response)"
    );

    match std::env::var("NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK").as_deref() {
        Ok("1") => assert!(
            document.is_ok(),
            "the direct link should be issued in a configuration confirmed on a real machine to be openable by Office"
        ),
        Ok("0") => assert!(
            document.is_err(),
            "issuing the direct link in a configuration Office cannot open makes an empty Office start and that is all"
        ),
        _ => {
            eprintln!("set NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=1/0 to assert the expected verdict")
        }
    }
}

/// #2627: on a real server, `create_file` does not change the content of an existing file
/// (`If-None-Match: *` → 412).
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_exclusive_create_keeps_existing_content() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");
    let work = format!(
        "{}/nextfiler-2627-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    // Nothing is left on the server even on a panic route (it goes away together with the working
    // collection).
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    let existing = work_path.join("exists.txt");
    {
        let mut writer = writable
            .open_write(&existing, Some(8), None, None)
            .expect("open_write");
        writer.write_all(b"original").expect("write");
        writer.flush().expect("flush");
    }

    let result = writable.create_file(&work_path, "exists.txt", None);
    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(read_all(&*fs, &existing), b"original");

    let created = writable
        .create_file(&work_path, "fresh.txt", None)
        .expect("a new name must be created");
    assert!(fs.exists(&created));
}

/// A publicly trusted HTTPS certificate is recognized as such, and a Strict client completes the
/// TLS handshake without any trust record (#3223). The host is one whose `OPTIONS /` succeeds
/// (measured 2026-11-27), so the request completing proves the handshake was accepted. The store is
/// a temporary one, so nothing is recorded.
#[test]
#[ignore = "requires network access to a public HTTPS host"]
fn live_public_https_certificate_needs_no_trust_record() {
    const PUBLIC_HOST: &str = "www.microsoft.com";
    let (dir, holder) = temp_holder();
    let captured = holder.probe_cert(PUBLIC_HOST, 443).expect("probe cert");
    eprintln!(
        "HTTPS cert: subject {:?}, issuer {:?}, platform_trusted {}",
        captured.subject, captured.issuer, captured.platform_trusted
    );
    assert!(captured.platform_trusted);
    assert!(captured.accepted_without_prompt());
    assert_ne!(captured.subject, captured.issuer, "not self-signed");

    let store = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("strict_trusted_certs.json"),
    ));
    let client = WebDavClient::new(
        PUBLIC_HOST,
        443,
        true,
        "",
        None,
        store.clone(),
        Duration::from_secs(20),
        Duration::from_secs(30),
        CertMode::Strict,
    )
    .expect("client builds");
    let result = block_on_async(client.probe_handshake()).expect("runtime");
    eprintln!("OPTIONS / over a Strict client: {result:?}");
    // The host answers `OPTIONS /` with a success, so an error of any kind (a refused
    // certificate, a timeout before the handshake) fails the test instead of passing unchecked.
    result.expect("a Strict client completes OPTIONS / without a trust record");
    assert!(store.get(PUBLIC_HOST, 443).is_none());
}

/// Answers every confirmation with "Overwrite all".
struct OverwriteAll;

impl crate::domain::job_ui::JobUiDelegate for OverwriteAll {
    fn ask_overwrite(
        &self,
        _: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> crate::domain::job_ui::OverwriteChoice {
        crate::domain::job_ui::OverwriteChoice::OverwriteAll
    }
}

/// `path=content` of every file below `dir`, sorted. `path` is relative to `dir`.
fn tree(fs: &dyn FileSystem, dir: &str) -> Vec<String> {
    let mut found = Vec::new();
    for item in collect_directory(fs, Path::new(dir)).expect("list") {
        let path = format!("{dir}/{}", item.name);
        if item.is_dir() {
            let below = tree(fs, &path);
            found.extend(below.iter().map(|row| format!("{}/{row}", item.name)));
        } else {
            let text = String::from_utf8(read_all(fs, Path::new(&path))).expect("text");
            found.push(format!("{}={text}", item.name));
        }
    }
    found.sort();
    found
}

/// Items of one job with the same name, against a real server (#3404): the server-side COPY / MOVE
/// and the streamed upload. The first one arrives, and the others stay and are listed.
///
/// Names that differ only in case are the same name on some servers (wsgidav on Windows) and two
/// names on others. Both are accepted, as long as no content is lost.
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_items_of_one_job_do_not_overwrite_each_other() {
    use crate::application::job_manager::{CopyJob, FileJob, JobContext, JobId, MoveJob};
    use crate::domain::file_system::TransferSource;
    use crate::domain::job_ui::UnattendedPolicy;

    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let work = format!(
        "{}/nextfiler-live-same-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let _guard = WorkDirGuard::create(&fs, PathBuf::from(&work));
    // The shell deletes the local sources of a move.
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let disk: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());

    let files = [
        ("a/old.txt", "new"),
        ("a/x.txt", "a"),
        ("b/x.txt", "b"),
        ("c/X.txt", "c"),
        ("a/sub/one.txt", "a1"),
        ("b/sub/one.txt", "b1"),
        ("b/sub/two.txt", "b2"),
        ("c/Sub/three.txt", "c3"),
    ];
    let tops = [
        "a/old.txt",
        "a/x.txt",
        "b/x.txt",
        "c/X.txt",
        "a/sub",
        "b/sub",
        "c/Sub",
    ];
    // `None` is the dialog. "Overwrite all" is answered for `old.txt`, which was there before.
    let policies = [
        Some(UnattendedPolicy::Overwrite),
        Some(UnattendedPolicy::Skip),
        None,
    ];

    let mut case = 0;
    for upload in [false, true] {
        for is_move in [false, true] {
            for unattended in policies {
                case += 1;
                let local = tempfile::tempdir().expect("temp dir");
                let root = format!("{work}/{case}");
                let dest = format!("{root}/d");
                let from = if upload {
                    local.path().display().to_string()
                } else {
                    root.clone()
                };
                let src_fs = if upload { &disk } else { &fs };
                let writable = src_fs.as_writable().expect("writable");
                let path = |rel: &str| {
                    let full = format!("{from}/{rel}");
                    PathBuf::from(if upload {
                        full.replace('/', "\\")
                    } else {
                        full
                    })
                };
                let on_server = fs.as_writable().expect("writable");
                mkdir(on_server, Path::new(&root)).expect("MKCOL");
                mkdir(on_server, Path::new(&dest)).expect("MKCOL");
                for dir in ["a", "b", "c", "a/sub", "b/sub", "c/Sub"] {
                    mkdir(writable, &path(dir)).expect("create a source folder");
                }
                let put = |w: &dyn WritableFileSystem, at: &Path, text: &str| {
                    let mut writer = w
                        .open_write(at, Some(text.len() as u64), None, None)
                        .expect("open_write");
                    writer.write_all(text.as_bytes()).expect("write");
                    writer.flush().expect("flush");
                };
                for (rel, text) in files {
                    put(writable, &path(rel), text);
                }

                put(on_server, Path::new(&format!("{dest}/old.txt")), "old");

                let paths: Vec<PathBuf> = tops.iter().map(|rel| path(rel)).collect();
                let names = tops
                    .iter()
                    .map(|rel| rel.rsplit('/').next().unwrap().to_string())
                    .collect();
                let items = TransferSource::all_from(paths, names, src_fs);
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let ctx = JobContext {
                    job_id: JobId::from_raw(0),
                    progress: &|_| {},
                    cancellation_token: &cancel,
                    ui: &OverwriteAll,
                    archive_password: None,
                    transfer_undo: Default::default(),
                    transfer_report: Default::default(),
                };
                macro_rules! run {
                    ($job:ident { $($extra:tt)* }) => {
                        $job {
                            items,
                            $($extra)*
                            dest: PathBuf::from(&dest),
                            dest_fs: fs.clone(),
                            hwnd: None,
                            acl: Default::default(),
                            preserve_dir_timestamps: false,
                            unattended,
                            timestamp_tolerance: Default::default(),
                            verify: false,
                        }
                        .execute(&ctx)
                    };
                }
                let result = if is_move {
                    run!(MoveJob {
                        probe_sources: Vec::new(),
                    })
                } else {
                    run!(CopyJob {
                        probe_sources: Vec::new(),
                    })
                };
                let label = format!("upload={upload} move={is_move} {unattended:?}");
                let report = ctx.transfer_report.take().expect("a report");
                let left: Vec<String> = report
                    .unfinished
                    .iter()
                    .map(|row| row.src.display().to_string().replace('\\', "/"))
                    .collect();
                let arrived = tree(fs.as_ref(), &dest);
                let kept: Vec<&str> = files
                    .iter()
                    .filter(|(rel, _)| src_fs.exists(&path(rel)))
                    .map(|(_, text)| *text)
                    .collect();
                eprintln!(
                    "{label}: {result:?}\n  arrived {arrived:?}\n  left {left:?}\n  kept {kept:?}"
                );
                result.unwrap_or_else(|e| panic!("{label}: {e}"));

                let has = |text: &str| arrived.iter().any(|row| row.ends_with(&format!("={text}")));
                let skips = unattended == Some(UnattendedPolicy::Skip);
                assert_eq!(has("new"), !skips, "{label}: what was there before");
                assert!(has("a") && has("a1"), "{label}: the first ones arrive");
                assert_eq!(kept.contains(&"a"), !is_move, "{label}: the source");
                assert!(!has("b") && !has("b1"), "{label}: the names are taken");
                // An upload merges as it goes. On the server, folders are merged beforehand only
                // when unattended, and not for a move: WebDAV cannot remove an emptied folder.
                assert_eq!(
                    has("b2"),
                    upload || (unattended.is_some() && !is_move),
                    "{label}: folders are merged"
                );
                for (rel, text) in files {
                    // A folder that stays as a whole is one row.
                    let listed = left.iter().any(|row| {
                        let (_, row) = row.split_at(from.len() + 1);
                        rel == row || rel.starts_with(&format!("{row}/"))
                    });
                    // Also `old.txt` ("new"): under Skip it stays beside the one at the destination
                    // and is listed as skipped (#3420).
                    assert_eq!(!has(text), listed, "{label}: {rel} is listed if it stays");
                    if rel.ends_with("old.txt") && !has(text) {
                        let kinds: Vec<_> = report
                            .unfinished
                            .iter()
                            .filter(|row| {
                                row.src
                                    .display()
                                    .to_string()
                                    .replace('\\', "/")
                                    .ends_with("old.txt")
                            })
                            .map(|row| row.kind.clone())
                            .collect();
                        assert!(
                            matches!(
                                kinds.as_slice(),
                                [crate::domain::file_system::UnfinishedKind::Skipped]
                            ),
                            "{label}: {rel} is listed once as skipped: {kinds:?}"
                        );
                    }
                    // A move keeps the whole source folder if something in it stays.
                    assert!(
                        kept.contains(&text) || (is_move && has(text)),
                        "{label}: {rel} is lost"
                    );
                }
            }
        }
    }
}
