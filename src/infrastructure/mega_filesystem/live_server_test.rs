//! Live verification against a real MEGA account (#2536, `#[ignore]`, not run in CI).
//!
//! A mock (mockito) returns only **responses that we decided**, so this is checked end to end
//! against the real MEGA. Whether the FS handles the **quirks found by measurement** correctly can
//! be known only here, in particular "it does not refuse a node with the same name", "attaching
//! `v:4` to `p` / `ca:1` to `f` returns no new node and returns the old tree", "an overwrite
//! produces a new node", and "the CTR decryption matches the condensed MAC".
//!
//! # The credentials resume a saved session (the password is not used)
//!
//! It resumes, with `MegaConnections::resolve`, the session (DPAPI) saved by "Connect to MEGA" once
//! in the app. **Neither the password nor the two-factor code is put in an environment variable**:
//!
//! ```text
//! set NEXTFILER_MEGA_LOGIN=<the email address used when connecting in the app>
//! cargo test --lib mega_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Passing `*` uses **the registered MEGA connection if there is exactly one** (the same rule as
//! `resolve("")`; if there are several it fails as ambiguous). This saves writing the sign-in name on
//! the command line.
//!
//! If the environment variable is not set, **the test exits successfully without verifying
//! anything**.
//!
//! # Only the folder one created oneself is touched
//!
//! It creates `nf-live-<time>-<pid>-<tag>` directly under the Cloud Drive root and operates only
//! inside it. When finished (even on a panic) it is removed by **permanent deletion**, so nothing
//! remains in the trash either. Existing items are not touched. As for writes, it **only reads** the
//! real data area (the saved session) and does not change the connection profile.

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::mega_filesystem::tree::MegaTree;
use crate::infrastructure::mega_filesystem::{MegaConnections, MegaFileSystem};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A size that spans several chunks (chunks grow from 128 KiB at the start up to 1 MiB; at about
/// 5 MiB it crosses several boundaries). A fraction is added so that the last chunk is partial.
const MULTI_CHUNK_LEN: usize = 5 * 1024 * 1024 + 123;

/// Reads the sign-in name from the environment variable. `None` if absent (the test is skipped). `*`
/// is read as an empty sign-in name (the only registered connection).
fn login_from_env() -> Option<String> {
    std::env::var("NEXTFILER_MEGA_LOGIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| if s.trim() == "*" { String::new() } else { s })
}

/// The caller skips if the environment variable is absent.
macro_rules! live_or_skip {
    () => {
        match login_from_env() {
            Some(login) => open_fs(&login),
            None => {
                eprintln!("skipping because NEXTFILER_MEGA_LOGIN is not set");
                return;
            }
        }
    };
}

/// Resolves the saved connection to get the FS (the session is resumed on the first operation).
fn open_fs(login: &str) -> Arc<MegaFileSystem> {
    MegaConnections::new()
        .resolve(login)
        .unwrap_or_else(|e| panic!("saved connection not resolved (connect in the app first): {e}"))
}

/// A conflict UI that always returns the specified choice.
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

/// A working folder dedicated to this test run. **It is removed by permanent deletion when dropped
/// (even on a panic)**.
struct WorkDir {
    fs: Arc<MegaFileSystem>,
    path: PathBuf,
}

impl WorkDir {
    /// Creates `nf-live-<time>-<pid>-<tag>` directly under the Cloud Drive root (a different name
    /// per test so that they are independent).
    fn create(fs: &Arc<MegaFileSystem>, tag: &str) -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("nf-live-{secs}-{}-{tag}", std::process::id());
        let path = writable(fs)
            .create_dir(Path::new("/"), &name, None)
            .expect("create the working folder");
        Self {
            fs: fs.clone(),
            path,
        }
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        mkdir(&self.fs, &self.path, name)
    }

    /// The item `name` directly beneath (the boundary path is taken from the **listing row**, not
    /// built from the name).
    fn item(&self, name: &str) -> FileItem {
        find(&self.fs, &self.path, name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable() {
            let _ = w.delete_items_permanently(
                std::slice::from_ref(&self.path),
                None,
                None,
                None,
                None,
            );
        }
    }
}

fn writable(fs: &MegaFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().expect("MEGA is writable")
}

fn mkdir(fs: &MegaFileSystem, parent: &Path, name: &str) -> PathBuf {
    writable(fs)
        .create_dir(parent, name, None)
        .unwrap_or_else(|e| panic!("create_dir {name}: {e}"))
}

/// Writes to `path` (for a new file `the parent's chain/name`, for an existing one the boundary path
/// of the listing row).
fn write_file(fs: &MegaFileSystem, path: &Path, body: &[u8], hint: bool) {
    let mut writer = writable(fs)
        .open_write(path, hint.then_some(body.len() as u64), None, None)
        .expect("open_write");
    // Write in small pieces (so that the stream through the channel is actually exercised).
    for chunk in body.chunks(64 * 1024) {
        writer.write_all(chunk).expect("write_all");
    }
    writer.flush().expect("flush");
}

/// Reads to the end. **Because it reads everything, it goes through to the condensed MAC check**
/// (on a mismatch `read_to_end` fails).
fn read_file(fs: &MegaFileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn list(fs: &MegaFileSystem, dir: &Path) -> Vec<FileItem> {
    collect_directory(fs, dir).expect("list_directory")
}

fn names(fs: &MegaFileSystem, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = list(fs, dir).into_iter().map(|i| i.name).collect();
    v.sort();
    v
}

fn find(fs: &MegaFileSystem, dir: &Path, name: &str) -> FileItem {
    list(fs, dir)
        .into_iter()
        .find(|i| i.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the listing of {}", dir.display()))
}

fn copy(
    fs: &MegaFileSystem,
    srcs: &[PathBuf],
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .copy_items(srcs, None, None, dest, None, &mut conflict, None, None)
        .map(|_| ())
}

fn mv(
    fs: &MegaFileSystem,
    srcs: &[PathBuf],
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .move_items(srcs, None, None, dest, None, &mut conflict, None, None)
        .map(|_| ())
}

/// A reproducible pseudo-random byte sequence (a body that compresses poorly).
fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64 ^ seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

// ─── Listing and creation ────────────────────────────────────────────

/// The root can be listed, and the folder that was created appears in the listing. Creating a
/// folder or file with the same name is **not refused by the server**, so the FS must turn it into
/// `AlreadyExists` with a prior check.
#[test]
#[ignore]
fn live_list_create_and_reject_duplicates() {
    let fs = live_or_skip!();
    list(&fs, Path::new("/"));

    let work = WorkDir::create(&fs, "create");
    assert!(
        fs.get_item(&work.path)
            .expect("get_item")
            .name
            .starts_with("nf-live-"),
        "the folder that was created can be looked up"
    );
    assert!(
        names(&fs, Path::new("/"))
            .iter()
            .any(|n| n.starts_with("nf-live-")),
        "the working folder appears in the root listing"
    );
    assert!(
        list(&fs, &work.path).is_empty(),
        "a freshly created folder is empty"
    );

    let sub = work.mkdir("sub");
    assert!(fs.try_exists(&sub).expect("try_exists"));
    let err = writable(&fs)
        .create_dir(&work.path, "sub", None)
        .expect_err("a folder with the same name cannot be created");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    let file = writable(&fs)
        .create_file(&work.path, "empty.txt", None)
        .expect("create_file");
    assert_eq!(fs.get_item(&file).expect("get_item").size, 0);
    let err = writable(&fs)
        .create_file(&work.path, "empty.txt", None)
        .expect_err("a file with the same name cannot be created");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    assert_eq!(names(&fs, &work.path), vec!["empty.txt", "sub"]);
}

// ─── Transfer ────────────────────────────────────────────────────────

/// Writing and reading back 0 bytes, a small file and several chunks (about 5 MiB) match (the read
/// back includes the MAC check). Both a write that announces the size and one that does not (it
/// accumulates into a temporary file).
#[test]
#[ignore]
fn live_upload_download_roundtrip() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "xfer");

    let cases: [(&str, Vec<u8>, bool); 5] = [
        ("zero.bin", Vec::new(), true),
        ("small.bin", pattern(1000, 1), true),
        ("small-nohint.bin", pattern(1000, 2), false),
        ("multi.bin", pattern(MULTI_CHUNK_LEN, 3), true),
        ("multi-nohint.bin", pattern(MULTI_CHUNK_LEN, 4), false),
    ];
    for (name, body, hint) in &cases {
        write_file(&fs, &work.path.join(name), body, *hint);
    }

    for (name, body, _) in &cases {
        let item = work.item(name);
        assert_eq!(item.size, body.len() as u64, "size of {name}");
        assert_eq!(&read_file(&fs, &item.path), body, "contents of {name}");
    }
}

// ─── Rename, move and copy ───────────────────────────────────────────

/// Rename, move and server-side copy (`copy_items`). A conflict with the same name follows the
/// choice in the conflict dialog.
#[test]
#[ignore]
fn live_rename_move_and_copy() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "ops");
    let body = pattern(300_000, 5);
    write_file(&fs, &work.path.join("a.bin"), &body, true);
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");

    // Rename: a conflict is refused.
    let a = work.item("a.bin").path;
    writable(&fs).rename(&a, "b.bin", None).expect("rename");
    assert_eq!(
        names(&fs, &work.path),
        vec!["b.bin", "dst", "src"],
        "the listing after the rename"
    );
    write_file(&fs, &work.path.join("other.bin"), b"x", true);
    let b = work.item("b.bin").path;
    let err = writable(&fs)
        .rename(&b, "other.bin", None)
        .expect_err("a rename onto the same name is refused");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    // Move: to src. It disappears from the origin.
    mv(&fs, &[b], &src, OverwriteChoice::Cancel).expect("move");
    assert!(!names(&fs, &work.path).contains(&"b.bin".to_string()));
    let moved = find(&fs, &src, "b.bin");
    assert_eq!(read_file(&fs, &moved.path), body, "contents after the move");

    // Copy: to dst. The original remains, and both can be read with the same contents.
    copy(
        &fs,
        std::slice::from_ref(&moved.path),
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert_eq!(names(&fs, &src), vec!["b.bin"]);
    let copied = find(&fs, &dst, "b.bin");
    assert_ne!(copied.path, moved.path, "a copy is a different node");
    assert_eq!(read_file(&fs, &copied.path), body, "contents of the copy");

    // Copy onto the same name → overwrite (the choice in the conflict dialog). It stays one entry,
    // and the contents are the newer one.
    let newer = pattern(1234, 6);
    write_file(&fs, &work.path.join("newer.bin"), &newer, true);
    let newer_item = work.item("newer.bin");
    writable(&fs)
        .rename(&newer_item.path, "b.bin", None)
        .expect("rename to b.bin");
    let newer_item = work.item("b.bin");
    copy(&fs, &[newer_item.path], &dst, OverwriteChoice::Overwrite).expect("copy overwrite");
    assert_eq!(
        names(&fs, &dst),
        vec!["b.bin"],
        "an overwrite stays one entry"
    );
    assert_eq!(
        read_file(&fs, &find(&fs, &dst, "b.bin").path),
        newer,
        "contents after the overwrite"
    );
}

/// `open_write` to an existing file replaces the contents, and only one entry remains in the
/// listing (`ov` produces a new node, and the old node disappears from the listing. The handle
/// changes).
#[test]
#[ignore]
fn live_overwrite_with_open_write() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "ow");
    write_file(&fs, &work.path.join("f.bin"), &pattern(2000, 7), true);
    let before = work.item("f.bin");

    let newer = pattern(MULTI_CHUNK_LEN, 8);
    write_file(&fs, &before.path, &newer, true);

    assert_eq!(names(&fs, &work.path), vec!["f.bin"], "stays one entry");
    let after = work.item("f.bin");
    assert_eq!(after.size, newer.len() as u64);
    assert_ne!(after.path, before.path, "an overwrite changes the handle");
    assert_eq!(read_file(&fs, &after.path), newer);
}

// ─── Deletion ────────────────────────────────────────────────────────

/// The attributes of a node in the trash (looks at whether `rr` is present; #2756). It fetches the
/// tree directly and looks it up.
fn raw_attributes(fs: &MegaFileSystem, handle: &str) -> Option<serde_json::Value> {
    let raw = crate::infrastructure::async_utils::block_on_async(fs.client().fetch_nodes(None))
        .expect("block_on_async")
        .expect("f");
    let session = fs.client().session().expect("session");
    MegaTree::from_fetch(raw, &session)
        .get(handle)
        .and_then(|n| n.attributes.clone())
}

fn last_segment(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// A normal deletion (to the trash) returns the restore key (the canonical chain), and
/// `restore_trashed` puts it back in its original place (#2756). When parent and child are deleted
/// separately, the child is not restored while the parent is in the trash, and is restored in the
/// order parent → child. A permanent deletion disappears from the listing.
#[test]
#[ignore]
fn live_delete_to_trash_restore_and_permanently() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "del");
    write_file(&fs, &work.path.join("t.bin"), b"trash", true);
    write_file(&fs, &work.path.join("p.bin"), b"perm", true);
    let folder = work.mkdir("folder");
    write_file(&fs, &folder.join("inner.bin"), b"inner", true);
    assert!(writable(&fs).supports_permanent_delete());
    assert!(writable(&fs).supports_trash_restore());

    let t = work.item("t.bin").path;
    let trashed = writable(&fs)
        .delete_items(std::slice::from_ref(&t), None, None, None, None)
        .expect("delete_items");
    assert_eq!(trashed.len(), 1);
    assert_eq!(
        trashed[0].trash, t,
        "the key is the canonical chain at the time of deletion"
    );
    assert_eq!(names(&fs, &work.path), vec!["folder", "p.bin"]);
    // Measurement (the basis of the docs): a bare `m` does not attach the attribute `rr` (the
    // original parent). If it starts to be attached, it would be worth revisiting the design in
    // which the implementation takes the original parent from the key.
    let attributes =
        raw_attributes(&fs, &last_segment(&t)).expect("attributes of the node in the trash");
    assert!(attributes.get("rr").is_none(), "{attributes:?}");

    let (outcome, result) = writable(&fs).restore_trashed(&trashed, None, None, None);
    result.expect("restore_trashed");
    assert_eq!(outcome.restored, std::slice::from_ref(&t));
    assert_eq!(names(&fs, &work.path), vec!["folder", "p.bin", "t.bin"]);
    assert_eq!(
        work.item("t.bin").path,
        t,
        "it comes back with the same handle"
    );
    assert_eq!(read_file(&fs, &t), b"trash");

    // Delete separately in the order child → parent.
    let inner = find(&fs, &folder, "inner.bin").path;
    let inner_key = writable(&fs)
        .delete_items(std::slice::from_ref(&inner), None, None, None, None)
        .expect("delete inner");
    let folder_key = writable(&fs)
        .delete_items(std::slice::from_ref(&folder), None, None, None, None)
        .expect("delete folder");
    let (outcome, result) = writable(&fs).restore_trashed(&inner_key, None, None, None);
    assert!(
        matches!(result, Err(AppError::MegaError(_))),
        "it is not restored while the parent is in the trash: {result:?}"
    );
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    let both: Vec<_> = folder_key.iter().chain(&inner_key).cloned().collect();
    let (outcome, result) = writable(&fs).restore_trashed(&both, None, None, None);
    result.expect("it is restored in the order parent → child");
    assert_eq!(outcome.restored.len(), 2);
    assert_eq!(names(&fs, &folder), vec!["inner.bin"]);

    writable(&fs)
        .delete_items_permanently(&[work.item("p.bin").path], None, None, None, None)
        .expect("delete_items_permanently");
    writable(&fs)
        .delete_items_permanently(&[work.item("folder").path], None, None, None, None)
        .expect("permanent deletion of the folder (with everything beneath)");
    assert_eq!(
        names(&fs, &work.path),
        vec!["t.bin"],
        "only the restored t.bin remains"
    );
}

/// If the original place has the same name, it is not restored and gives `AlreadyExists` (the server
/// does not refuse the same name, so sending it would put them side by side). After the same name
/// is moved out of the way, it is restored.
#[test]
#[ignore]
fn live_restore_refuses_name_conflict() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "restore-conflict");
    write_file(&fs, &work.path.join("c.bin"), b"old", true);
    let trashed = writable(&fs)
        .delete_items(&[work.item("c.bin").path], None, None, None, None)
        .expect("delete_items");
    write_file(&fs, &work.path.join("c.bin"), b"new", true);

    let (outcome, result) = writable(&fs).restore_trashed(&trashed, None, None, None);
    assert!(
        matches!(&result, Err(AppError::AlreadyExists(n)) if n == "c.bin"),
        "{result:?}"
    );
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    assert_eq!(
        names(&fs, &work.path),
        vec!["c.bin"],
        "they do not line up side by side"
    );
    assert_eq!(read_file(&fs, &work.item("c.bin").path), b"new");

    // Moving the same name out of the way lets it be restored (this also serves as the cleanup that
    // leaves nothing in the trash).
    writable(&fs)
        .rename(&work.item("c.bin").path, "c-new.bin", None)
        .expect("rename");
    writable(&fs)
        .restore_trashed(&trashed, None, None, None)
        .1
        .expect("restore after rename");
    assert_eq!(names(&fs, &work.path), vec!["c-new.bin", "c.bin"]);
    assert_eq!(read_file(&fs, &work.item("c.bin").path), b"old");
}

// ─── Reflecting changes by other clients (sc; #2757) ─────────────────

/// Creation, rename, move, upload, overwrite, sending to the trash and permanent deletion in another
/// FS (another tree) become visible through the `sc` difference once the interval has passed. The
/// observing side sends `f` only the first time.
#[test]
#[ignore]
fn live_sc_reflects_other_changes() {
    let Some(login) = login_from_env() else {
        eprintln!("skipping because NEXTFILER_MEGA_LOGIN is not set");
        return;
    };
    let base = open_fs(&login);
    let work = WorkDir::create(&base, "sc");

    // With the same session, have two trees: the observing side with a shortened interval, and the
    // side that makes the changes.
    let observer = MegaFileSystem::new(base.client().clone(), login.clone())
        .with_poll_interval(Duration::from_secs(1));
    let settle = || std::thread::sleep(Duration::from_millis(1200));
    assert!(list(&observer, &work.path).is_empty());

    let x = mkdir(&base, &work.path, "x");
    let y = mkdir(&base, &work.path, "y");
    mkdir(&base, &y, "inner");
    // Using the local tree within the interval is covered by the unit tests (here the interval is
    // exceeded by the round trips of creation alone).
    settle();
    assert_eq!(names(&observer, &work.path), vec!["x", "y"], "creation");

    writable(&base).rename(&x, "x2", None).expect("rename");
    mv(
        &base,
        std::slice::from_ref(&y),
        &x,
        OverwriteChoice::Overwrite,
    )
    .expect("move");
    let file = work.path.join("f.bin");
    write_file(&base, &file, b"v1", true);
    let file = work.item("f.bin").path;
    write_file(&base, &file, b"v2", true);
    settle();
    assert_eq!(
        names(&observer, &work.path),
        vec!["f.bin", "x2"],
        "rename, move and overwrite"
    );
    let x2 = find(&observer, &work.path, "x2").path;
    assert_eq!(names(&observer, &x2), vec!["y"], "move destination");
    let moved_y = find(&observer, &x2, "y").path;
    assert_eq!(
        names(&observer, &moved_y),
        vec!["inner"],
        "what is beneath the moved item also remains"
    );
    let observed_file = find(&observer, &work.path, "f.bin").path;
    assert_eq!(
        read_file(&observer, &observed_file),
        b"v2",
        "contents after the overwrite"
    );

    let current = work.item("f.bin").path;
    writable(&base)
        .delete_items(std::slice::from_ref(&current), None, None, None, None)
        .expect("trash");
    let x2_base = work.item("x2").path;
    writable(&base)
        .delete_items_permanently(std::slice::from_ref(&x2_base), None, None, None, None)
        .expect("permanent delete");
    settle();
    assert!(
        names(&observer, &work.path).is_empty(),
        "sent to the trash and permanent deletion"
    );

    assert_eq!(
        observer.full_fetch_count(),
        1,
        "it catches up by differences and does not fetch again"
    );
}

// ─── Measurement probe of sc (action packets; #2757) ─────────────────

/// A summary of a packet (ciphertext and keys are not output).
fn summarize_packet(packet: &serde_json::Value) -> String {
    let kind = packet["a"].as_str().unwrap_or("?");
    let mut keys: Vec<&str> = packet
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort();
    let mut out = format!("{kind} keys={keys:?}");
    if let Some(n) = packet["n"].as_str() {
        out.push_str(&format!(" n={n}"));
    }
    if let Some(m) = packet.get("m") {
        out.push_str(&format!(" m={m}"));
    }
    for list in ["f", "f2"] {
        if let Some(nodes) = packet["t"][list].as_array() {
            let shown: Vec<String> = nodes
                .iter()
                .map(|n| {
                    format!(
                        "{}<-{} t{}",
                        n["h"].as_str().unwrap_or("?"),
                        n["p"].as_str().unwrap_or(""),
                        n["t"]
                    )
                })
                .collect();
            out.push_str(&format!(" t.{list}={shown:?}"));
        }
    }
    out
}

/// Pulls sc from `sn` until it catches up, and outputs the time taken by each response and a
/// summary of its contents. Returns the last `sn`.
fn drain_sc(fs: &MegaFileSystem, mut sn: String, label: &str) -> String {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::client::ActionFetch;
    for round in 0..10 {
        let started = std::time::Instant::now();
        let fetched = block_on_async(fs.client().fetch_actions(&sn, None))
            .and_then(|r| r)
            .unwrap_or_else(|e| panic!("sc ({label}): {e}"));
        let elapsed = started.elapsed();
        let ActionFetch::Batch(batch) = fetched else {
            panic!("sc ({label}): resync requested");
        };
        eprintln!(
            "[sc {label} #{round}] {elapsed:?} packets={} ir={} w={} sn={:?}",
            batch.packets.len(),
            batch.incomplete,
            batch.wait_url.is_some(),
            batch.sn
        );
        for packet in &batch.packets {
            eprintln!("    {}", summarize_packet(packet));
        }
        if let Some(next) = batch.sn {
            sn = next;
        }
        if batch.wait_url.is_some() || (!batch.incomplete && batch.packets.is_empty()) {
            break;
        }
    }
    sn
}

/// Measures the shape and timing of sc responses (including the echo of one's own operations). Read
/// the values with `--nocapture`.
#[test]
#[ignore]
fn live_sc_probe_packet_shapes() {
    use crate::infrastructure::async_utils::block_on_async;
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "scprobe");
    let started = std::time::Instant::now();
    let raw = block_on_async(fs.client().fetch_nodes(None))
        .and_then(|r| r)
        .expect("f");
    eprintln!("[f] {:?} nodes={}", started.elapsed(), raw.nodes.len());
    let mut sn = drain_sc(&fs, raw.sn, "caught-up");
    sn = drain_sc(&fs, sn, "caught-up-again");

    let a = mkdir(&fs, &work.path, "a");
    let b = mkdir(&fs, &work.path, "b");
    mkdir(&fs, &a, "child");
    sn = drain_sc(&fs, sn, "mkdir a, b, a/child");

    writable(&fs).rename(&b, "b2", None).expect("rename");
    sn = drain_sc(&fs, sn, "rename b -> b2");

    let b2 = work.item("b2").path;
    mv(
        &fs,
        std::slice::from_ref(&a),
        &b2,
        OverwriteChoice::Overwrite,
    )
    .expect("move");
    sn = drain_sc(&fs, sn, "move a (with child) into b2");

    let file = work.path.join("f.bin");
    write_file(&fs, &file, b"v1", true);
    sn = drain_sc(&fs, sn, "upload f.bin");
    let file = work.item("f.bin").path;
    write_file(&fs, &file, b"v2", true);
    sn = drain_sc(&fs, sn, "overwrite f.bin");

    let file = work.item("f.bin").path;
    writable(&fs)
        .delete_items(std::slice::from_ref(&file), None, None, None, None)
        .expect("trash");
    sn = drain_sc(&fs, sn, "trash f.bin");

    writable(&fs)
        .delete_items_permanently(std::slice::from_ref(&b2), None, None, None, None)
        .expect("permanent delete");
    drain_sc(&fs, sn, "permanently delete b2");
}

// ─── Measurement on a large account (#2757) ──────────────────────────

/// Fetches the whole with `f`, decrypts it, and outputs the time taken (communication + JSON
/// parsing / decryption).
fn measure_full_fetch(fs: &MegaFileSystem, label: &str) -> MegaTree {
    use crate::infrastructure::async_utils::block_on_async;
    let session = fs.client().session().expect("session");
    let started = std::time::Instant::now();
    let raw = block_on_async(fs.client().fetch_nodes(None))
        .and_then(|r| r)
        .expect("f");
    let fetched = started.elapsed();
    let nodes = raw.nodes.len();
    let decrypt_started = std::time::Instant::now();
    let tree = MegaTree::from_fetch(raw, &session);
    eprintln!(
        "[f {label}] nodes={nodes} f+parse={fetched:?} decrypt={:?}",
        decrypt_started.elapsed()
    );
    tree
}

/// Pulls sc from `tree.sn` until it catches up, applies it to `tree`, and outputs the time taken
/// (communication / application).
fn measure_catch_up(fs: &MegaFileSystem, tree: &mut MegaTree, label: &str) {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::client::ActionFetch;
    let session = fs.client().session().expect("session");
    let (mut network, mut apply) = (Duration::ZERO, Duration::ZERO);
    let (mut responses, mut packets) = (0, 0);
    let mut total = crate::infrastructure::mega_filesystem::tree::ApplySummary::default();
    loop {
        let started = std::time::Instant::now();
        let fetched = block_on_async(fs.client().fetch_actions(&tree.sn, None))
            .and_then(|r| r)
            .expect("sc");
        network += started.elapsed();
        let ActionFetch::Batch(batch) = fetched else {
            panic!("sc ({label}): resync requested");
        };
        responses += 1;
        packets += batch.packets.len();
        let started = std::time::Instant::now();
        let summary = tree.apply_actions(&batch.packets, batch.sn, &session);
        apply += started.elapsed();
        total.added += summary.added;
        total.moved += summary.moved;
        total.removed += summary.removed;
        total.updated += summary.updated;
        if !batch.incomplete || responses >= 50 {
            break;
        }
    }
    eprintln!(
        "[sc {label}] responses={responses} packets={packets} network={network:?} apply={apply:?} {total:?} tree_nodes={}",
        tree.len()
    );
}

/// Creates `NEXTFILER_MEGA_BULK` (default 10000) folders in the working folder and compares the time
/// taken by `f` (the full set) and `sc` (the difference). Read the values with
/// `--release --nocapture`. What was created is removed by permanent deletion.
#[test]
#[ignore]
fn live_measure_large_tree() {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::filesystem::new_folder_node;
    use serde_json::json;
    const BATCH: usize = 1000;
    let fs = live_or_skip!();
    let count: usize = std::env::var("NEXTFILER_MEGA_BULK")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let work = WorkDir::create(&fs, "bulk");
    let parent = last_segment(&work.path);
    let master = fs.client().session().expect("session").master_key;

    let mut tree = measure_full_fetch(&fs, "before");
    let started = std::time::Instant::now();
    for start in (0..count).step_by(BATCH) {
        let nodes: Vec<serde_json::Value> = (start..(start + BATCH).min(count))
            .map(|i| {
                let mut node = new_folder_node(&master, &format!("bulk-{i:05}")).expect("node");
                // A temporary handle that distinguishes the nodes within a single `p` (the server
                // reassigns it).
                node["h"] = json!(format!("{i:08}"));
                node
            })
            .collect();
        block_on_async(fs.client().put_nodes(&parent, nodes, None))
            .and_then(|r| r)
            .expect("p");
    }
    eprintln!("[create] {count} folders in {:?}", started.elapsed());

    measure_catch_up(&fs, &mut tree, &format!("after creating {count}"));
    let full = measure_full_fetch(&fs, "after");
    assert_eq!(
        tree.len(),
        full.len(),
        "the tree caught up by differences and the full set are the same size"
    );
    assert_eq!(tree.children(&parent).len(), count);

    let started = std::time::Instant::now();
    block_on_async(fs.client().delete_node(&parent, None))
        .and_then(|r| r)
        .expect("d");
    eprintln!("[delete] work folder in {:?}", started.elapsed());
    measure_catch_up(&fs, &mut tree, &format!("after deleting {count}"));
    assert!(tree.get(&parent).is_none());
}
