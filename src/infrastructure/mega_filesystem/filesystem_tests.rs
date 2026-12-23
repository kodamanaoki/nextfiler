//! Unit tests of [`filesystem`](super) (run against a mockito mock server).
//!
//! There are four main points:
//!
//! 1. **Same names line up**. The server does not refuse creating, renaming, moving or copying onto
//!    the same name, so neglecting the prior check silently increases duplicates. They assert from
//!    the command record that `p` / `m` / `a` were **not sent**.
//! 2. **One's own operations are reflected into the tree immediately**. The number of `f` is bound
//!    with `expect`, guarding against a shape in which items appear in the listing by relying on a
//!    re-fetch.
//! 3. **The content of the encryption sent**. The `k` of `p` (the key wrapped with the master key)
//!    and `a` (the attributes) are decrypted and checked.
//! 4. **A transfer onto oneself or into one's own subtree is rejected before the API**.

use super::*;
use crate::domain::EmptyDirRemoval;
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::infrastructure::mega_filesystem::crypto::{
    aes_ctr_apply, chunk_mac, condense_macs, pack_file_key, unpack_file_key,
};
use crate::infrastructure::mega_filesystem::test_support::*;
use mockito::Matcher;
use std::collections::HashMap;
use std::time::UNIX_EPOCH;

const DOCS_A: &str = "DIRA0001";
const DOCS_B: &str = "DIRB0002";
const SUB: &str = "SUBC0003";
const FILE_A: &str = "FILE0001";
const FILE_B: &str = "FILE0002";
const FILE_B2: &str = "FILE0003";
/// The upload completion token (36 characters).
const TOKEN: &str = "TOKEN_TOKEN_TOKEN_TOKEN_TOKEN_TOKEN1";
/// The handle `respond_p` assigns to the first new node.
const NEW0: &str = "NEW00000";

/// Directly under the root, `docs` (two of the same name) and `a.txt`; inside `docs`(A), `sub` and
/// `b.txt`; inside `docs`(B), another `b.txt`.
fn tree_nodes() -> Vec<Value> {
    vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(DOCS_B, ROOT, "docs"),
        folder(SUB, DOCS_A, "sub"),
        file_with(
            FILE_A,
            ROOT,
            "a.txt",
            5,
            file_packed(FILE_A),
            Some(json!({"c": fingerprint(1_700_000_500), "lbl": 2})),
        ),
        file(FILE_B, DOCS_A, "b.txt", 3),
        file(FILE_B2, DOCS_B, "b.txt", 4),
    ]
}

/// The response of `p`. It attaches the nodes sent to the parent with new handles (`NEW0000i`) and
/// returns them. The `p` of an element beneath (the original parent's handle) is read as the new
/// handle of the node created earlier.
fn respond_p(command: &Value) -> Option<String> {
    let nodes = command["n"].as_array()?;
    let mut new_of: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        let handle = format!("NEW{i:05}");
        new_of.insert(node["h"].as_str()?.to_string(), handle.clone());
        let parent = match node.get("p").and_then(Value::as_str) {
            Some(p) => new_of.get(p)?.clone(),
            None => command["t"].as_str()?.to_string(),
        };
        out.push(json!({
            "h": handle, "p": parent, "u": ME, "t": node["t"],
            "a": node["a"], "k": node["k"], "s": 1, "ts": 1_700_000_001i64,
        }));
    }
    Some(json!([{ "f": out }]).to_string())
}

/// The standard response that answers `p` (node creation) and `u` (upload URL).
fn standard(command: &Value, url: &str) -> Option<String> {
    match command["a"].as_str()? {
        "p" => respond_p(command),
        "u" => Some(format!(r#"[{{"p":"{url}/ul"}}]"#)),
        _ => None,
    }
}

fn mega() -> Mega {
    Mega::new(&tree_nodes(), standard)
}

fn fs_of(mega: &Mega) -> MegaFileSystem {
    MegaFileSystem::new(mega.client(), "me@example.com".to_string())
}

fn list(fs: &MegaFileSystem, path: &str) -> Vec<FileItem> {
    let mut sink = VecSink::default();
    fs.list_directory(Path::new(path), &mut sink, None).unwrap();
    sink.items
}

fn names(items: &[FileItem]) -> Vec<String> {
    items.iter().map(|i| i.name.clone()).collect()
}

/// A conflict UI that always returns the specified choice.
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

fn copy_with(
    fs: &MegaFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
    dest_names: Option<&[Option<String>]>,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().copy_items_partial(
        &[PathBuf::from(src)],
        None,
        dest_names,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
        false,
    )
}

fn move_with(
    fs: &MegaFileSystem,
    choice: OverwriteChoice,
    src: &str,
    dest: &str,
    dest_names: Option<&[Option<String>]>,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from(src)],
        None,
        dest_names,
        Path::new(dest),
        None,
        &mut conflict,
        None,
        None,
    )
}

fn writable(fs: &MegaFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().unwrap()
}

// ─── Listing and queries ─────────────────────────────────────────────

/// Decrypts and lines up the names, and shows two folders with the same name as separate rows with
/// different handles (different boundary paths). The modification date is the attribute `c` if
/// present, otherwise the creation time.
#[test]
fn list_directory_decrypts_names_and_keeps_duplicates() {
    let m = mega();
    let fs = fs_of(&m);
    let items = list(&fs, "/");
    assert_eq!(names(&items), ["docs", "docs", "a.txt"]);
    let paths: Vec<_> = items
        .iter()
        .map(|i| i.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["/DIRA0001", "/DIRB0002", "/FILE0001"]);
    assert!(items[0].is_dir() && items[1].is_dir() && !items[2].is_dir());
    assert_eq!(items[2].size, 5);
    assert_eq!(
        items[2].last_modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_500))
    );
    assert_eq!(
        items[0].last_modified,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );

    // The path of a row beneath is the parent's boundary path with the handle appended (not built
    // from the name).
    let sub = list(&fs, "/DIRA0001");
    assert_eq!(names(&sub), ["sub", "b.txt"]);
    assert_eq!(sub[0].path, PathBuf::from("/DIRA0001/SUBC0003"));
    assert_eq!(sub[1].path, PathBuf::from("/DIRA0001/FILE0002"));
    // The same even if passed with the Windows `\` separator.
    assert_eq!(names(&list(&fs, r"\DIRA0001")), ["sub", "b.txt"]);

    // A file cannot be listed.
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/FILE0001"), &mut sink, None),
        Err(AppError::InvalidPath(_))
    ));
}

#[test]
fn get_item_and_try_exists() {
    let m = mega();
    let fs = fs_of(&m);
    let item = fs.get_item(Path::new("/DIRA0001/FILE0002")).unwrap();
    assert_eq!(item.name, "b.txt");
    assert_eq!(item.size, 3);
    assert_eq!(item.path, PathBuf::from("/DIRA0001/FILE0002"));
    assert_eq!(fs.get_item(Path::new("/")).unwrap().name, "me@example.com");
    assert_eq!(
        fs.get_display_name(Path::new("/DIRA0001/FILE0002")),
        Some("b.txt".to_string())
    );

    assert!(fs.try_exists(Path::new("/FILE0001")).unwrap());
    assert!(fs.exists(Path::new("/FILE0001")));
    // A handle that does not exist, or a chain whose parent-child relationships are off, is
    // PathNotFound = `Ok(false)`.
    assert!(!fs.try_exists(Path::new("/ZZZZZZZZ")).unwrap());
    assert!(!fs.try_exists(Path::new("/DIRB0002/FILE0002")).unwrap());
    // Even if the job layer composes the destination of a new file as `the parent's chain/name` and
    // asks, it is "does not exist" rather than an error.
    assert!(!fs.try_exists(Path::new("/DIRA0001/new.txt")).unwrap());
    assert!(matches!(
        fs.get_item(Path::new("/ZZZZZZZZ")),
        Err(AppError::PathNotFound(_))
    ));
}

/// PR #3477 review: `sub` holds a file whose name is spelled like the handle of a file that is gone
/// from it. Asked about many paths, the gone one is not there; `try_exists` finds the namesake. The
/// same through search results, which are the source of a move from there. Fails when: a handle is
/// looked up as a name, an item that is there, the root or a name is not found, or the search file
/// system does not pass the question or the count of the answers on (#3484).
#[test]
fn try_exists_each_does_not_take_a_namesake_for_a_gone_handle() {
    let mut nodes = tree_nodes();
    nodes.push(file("NAMESAKE", SUB, "GONE0001", 3));
    let m = Mega::new(&nodes, standard);
    let mega: Arc<dyn FileSystem> = Arc::new(fs_of(&m));
    let search = crate::infrastructure::search_filesystem::SearchFileSystem::new(
        mega.clone(),
        crate::domain::virtual_path::VirtualPath::from_string("mega://me@example.com/"),
        crate::domain::virtual_path::SearchQuery::new("sub"),
    );
    for fs in [mega, Arc::new(search)] {
        asks_by_handle(fs.as_ref());
    }
}

fn asks_by_handle(fs: &dyn FileSystem) {
    let gone = PathBuf::from("/DIRA0001/SUBC0003/GONE0001");
    assert!(fs.try_exists(&gone).unwrap(), "by name");

    let paths = [
        gone,
        "/DIRA0001/SUBC0003/NAMESAKE".into(),
        "/DIRB0002/FILE0002".into(),
        "/".into(),
        "/DIRA0001/b.txt".into(),
    ];
    let counted = std::cell::Cell::new(0);
    let count = |n: usize| counted.set(counted.get() + n);
    let answers = fs.try_exists_each(&paths, None, &count);
    assert_eq!(
        counted.get(),
        paths.len(),
        "the answers are counted (#3484)"
    );
    let answers: Vec<bool> = answers.into_iter().map(Result::unwrap).collect();
    assert_eq!(answers, [false, true, false, true, true]);

    let canceled = AtomicBool::new(true);
    let answers = fs.try_exists_each(&paths, Some(&canceled), &|_| {});
    assert_eq!(answers.len(), paths.len());
    assert!(
        answers
            .iter()
            .all(|a| matches!(a, Err(AppError::OperationCancelled)))
    );
}

/// If communication fails, it is raised as an `Err` as it is. Collapsing "could not be confirmed"
/// into "does not exist" becomes the basis of a disappearance judgment or an unconfirmed overwrite
/// (#2139).
#[test]
fn try_exists_surfaces_communication_failure() {
    let mut server = mockito::Server::new();
    let _cs = server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .with_status(500)
        .create();
    let fs = MegaFileSystem::new(client_for(&server), "me@example.com".to_string());
    assert!(fs.try_exists(Path::new("/FILE0001")).is_err());
    assert!(fs.try_exists_each(&["/FILE0001".into()], None, &|_| {})[0].is_err());
    assert!(
        !fs.exists(Path::new("/FILE0001")),
        "`exists` folds to false as the compatibility form"
    );
}

// ─── Catching up by differences (sc; #2757) ──────────────────────────

/// The response of `sc` (the packets and the `sn` after applying).
fn sc_batch(packets: Value, sn: &str) -> String {
    json!({"a": packets, "sn": sn}).to_string()
}

/// Within the interval (default 10 seconds) it does not communicate: for two listings and a query,
/// `f` is once only and `sc` is zero times.
#[test]
fn tree_is_fetched_once_and_not_polled_within_the_interval() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    list(&fs, "/DIRA0001");
    assert!(fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
    assert!(m.sc_queries().is_empty());
}

/// Once the interval has passed, it catches up with `sc` without fetching `f` again, and changes by
/// other clients (create, rename, delete) become visible. The next `sc` is pulled from the advanced
/// `sn`.
#[test]
fn stale_tree_catches_up_with_sc_without_refetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc(sc_batch(
        json!([
            {"a": "t", "t": {"f": [folder("ELSE0001", ROOT, "elsewhere")]}},
            {"a": "d", "n": FILE_A},
        ]),
        "sn-2",
    ));
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "elsewhere"]);
    list(&fs, "/");
    m.assert_fetches();
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
}

/// If `sn` is too old (`-6`), it is fetched again with `f`.
#[test]
fn sc_etoomany_falls_back_to_full_fetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(2), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-6");
    list(&fs, "/");
    m.assert_fetches();
}

/// A failure of `sc` goes on with the tree at hand if within the TTL since it last caught up (`f` is
/// not sent), and fetches again with `f` if the TTL has passed.
#[test]
fn sc_failure_keeps_the_tree_within_ttl_then_refetches() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-1");
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "a.txt"]);
    m.assert_fetches();

    let m = Mega::with_fetch_count(&tree_nodes(), Some(2), standard);
    let fs = fs_of(&m)
        .with_poll_interval(Duration::ZERO)
        .with_tree_ttl(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-1");
    list(&fs, "/");
    m.assert_fetches();
}

/// If `sc` gives `-15` (session expiry), it is `Unauthorized`, and the marker is set so that the
/// connection holder can guide the user to sign in again.
#[test]
fn sc_esid_marks_the_session_expired() {
    let m = mega();
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::Unauthorized)
    ));
    assert!(fs.is_session_expired());
}

/// #2885: Even if an `sc` sent with the old session returns `-15` after the session was switched by
/// signing in again, the FS after the switch is not treated as expired — if the marker were set, the
/// connection holder would remove and retire the valid FS at the next resolution, and tabs and
/// running jobs could no longer operate.
#[test]
fn sc_esid_for_the_session_replaced_while_waiting_does_not_mark_the_new_one() {
    let m = mega();
    let fs = Arc::new(fs_of(&m).with_poll_interval(Duration::ZERO));
    list(&fs, "/");
    let switching = fs.clone();
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        let mut renewed = session();
        renewed.sid = crate::infrastructure::mega_filesystem::crypto::b64_encode(&[0x5Au8; 43]);
        switching.adopt_session(renewed);
    }));
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::Unauthorized)
    ));
    assert!(
        !fs.is_session_expired(),
        "the expiry of the old session was carried over to the session after the switch"
    );
    // An expiry after the switch sets the marker as before.
    m.sc.lock().unwrap().before_respond = None;
    m.push_sc("-15");
    let mut sink = VecSink::default();
    assert!(fs.list_directory(Path::new("/"), &mut sink, None).is_err());
    assert!(fs.is_session_expired());
}

/// If one's own operation is written to the tree while waiting for the response of `sc`, it pulls
/// once more. The response that was being waited for reflects the state before the operation (here,
/// another client's old move returns `docs`(B) to the root), so returning it as is would make the
/// operation look rolled back. It takes in up to the next response, which carries the echo of the
/// operation.
#[test]
fn own_change_during_poll_is_not_lost() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    // While waiting for the response, we moved `docs`(B) into `docs`(A) (the reflection after `m`
    // succeeds).
    let (tree, client, generation) = (fs.tree.clone(), fs.client.clone(), fs.generation.clone());
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        update_tree(&tree, &client, &generation, |tree, _| {
            tree.apply_move(DOCS_B, DOCS_A);
        });
    }));
    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": DOCS_B, "m": 1},
            {"a": "t", "t": {"f": [folder(DOCS_B, ROOT, "docs")]}},
        ]),
        "sn-2",
    ));
    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": DOCS_B, "m": 1},
            {"a": "t", "t": {"f": [folder(DOCS_B, DOCS_A, "docs")]}},
        ]),
        "sn-3",
    ));
    let items = list(&fs, "/DIRA0001");
    assert!(
        items
            .iter()
            .any(|i| i.path == Path::new("/DIRA0001/DIRB0002")),
        "one's own move remains: {:?}",
        names(&items)
    );
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// If the tree was replaced by a re-fetch of `f` while waiting for the response, the old difference
/// is discarded.
#[test]
fn sc_batch_for_a_replaced_tree_is_discarded() {
    let m = Mega::with_fetch_count(&tree_nodes(), None, standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    let tree = fs.tree.clone();
    m.sc.lock().unwrap().before_respond = Some(Arc::new(move || {
        lock(&tree).as_mut().unwrap().sn = "sn-new".to_string();
    }));
    m.push_sc(sc_batch(json!([{"a": "d", "n": FILE_A}]), "sn-2"));
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs", "a.txt"]);
    assert_eq!(lock(&fs.tree).as_ref().unwrap().sn, "sn-new");
}

#[test]
fn retire_blocks_further_operations() {
    let m = mega();
    let fs = fs_of(&m);
    list(&fs, "/");
    fs.retire();
    let mut sink = VecSink::default();
    assert!(matches!(
        fs.list_directory(Path::new("/"), &mut sink, None),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/"), "x", None),
        Err(AppError::FileSystemRetired(_))
    ));
    assert!(m.sent("p").is_empty());
}

#[test]
fn declared_capabilities() {
    let m = mega();
    let fs = fs_of(&m);
    let w = writable(&fs);
    assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    assert!(fs.list_drives().unwrap().is_empty());
    assert!(!w.requires_create_before_write());
    assert!(w.supports_native_transfer());
    assert!(w.supports_permanent_delete());
    assert!(w.supports_trash_restore());
    assert!(matches!(
        w.update_timestamps(Path::new("/FILE0001"), None, None, None, None),
        Err(AppError::Io(_))
    ));
    assert!(w.set_attributes(Path::new("/FILE0001"), 0).is_err());
}

// ─── Creation ────────────────────────────────────────────────────────

/// If the same name exists, `AlreadyExists` without sending `p` (the server does not refuse, so
/// sending would duplicate).
#[test]
fn create_dir_rejects_existing_name_without_calling_p() {
    let m = mega();
    let fs = fs_of(&m);
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/"), "docs", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/DIRA0001"), "sub", None),
        Err(AppError::AlreadyExists(_))
    ));
    // It cannot be created under a file.
    assert!(matches!(
        writable(&fs).create_dir(Path::new("/FILE0001"), "x", None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(m.sent("p").is_empty(), "p is never sent");
}

/// The folder that was created appears in the listing without waiting for a re-fetch. The content of
/// `p` is the attributes `{"n": name}` encrypted with a random key, and the key wrapped with the
/// master key.
#[test]
fn create_dir_shows_in_listing_without_refetch() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let created = writable(&fs)
        .create_dir(Path::new("/DIRA0001"), "fresh", None)
        .unwrap();
    assert_eq!(created, PathBuf::from(format!("/DIRA0001/{NEW0}")));

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    let node = &puts[0]["n"][0];
    assert_eq!(node["t"], 1);
    let key: [u8; 16] = unwrap_key(node["k"].as_str().unwrap()).try_into().unwrap();
    assert_eq!(decrypt_at(node["a"].as_str().unwrap(), &key)["n"], "fresh");

    assert_eq!(names(&list(&fs, "/DIRA0001")), ["sub", "b.txt", "fresh"]);
    assert!(fs.get_item(&created).unwrap().is_dir());
    m.assert_fetches();
}

#[test]
fn create_file_makes_an_empty_node_and_rejects_existing_name() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = m
        .server
        .mock("POST", "/ul/0")
        .match_body(Matcher::Exact(String::new()))
        .with_body(TOKEN)
        .expect(1)
        .create();
    let fs = fs_of(&m);

    let created = writable(&fs)
        .create_file(Path::new("/DIRA0001"), "empty.txt", None)
        .unwrap();
    assert_eq!(created, PathBuf::from(format!("/DIRA0001/{NEW0}")));
    chunk.assert();
    let uploads = m.sent("u");
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0]["s"], 0);
    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert!(
        puts[0]["n"][0].get("ov").is_none(),
        "a new creation does not use ov"
    );
    assert_eq!(puts[0]["n"][0]["h"], TOKEN);

    assert!(names(&list(&fs, "/DIRA0001")).contains(&"empty.txt".to_string()));
    // A same name is not created (neither u nor p increases).
    assert!(matches!(
        writable(&fs).create_file(Path::new("/DIRA0001"), "b.txt", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert_eq!(m.sent("u").len(), 1);
    assert_eq!(m.sent("p").len(), 1);
    m.assert_fetches();
}

// ─── Rename ──────────────────────────────────────────────────────────

#[test]
fn rename_rejects_sibling_name() {
    let m = mega();
    let fs = fs_of(&m);
    // It cannot take the same name as the sibling `docs` directly under the root.
    assert!(matches!(
        writable(&fs).rename(Path::new("/FILE0001"), "docs", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        writable(&fs).rename(Path::new("/DIRA0001/FILE0002"), "sub", None),
        Err(AppError::AlreadyExists(_))
    ));
    // The same name as the current one does nothing.
    writable(&fs)
        .rename(Path::new("/DIRA0001/FILE0002"), "b.txt", None)
        .unwrap();
    // The `b.txt` in a different parent (DIRB0002) is not a sibling.
    writable(&fs)
        .rename(Path::new("/DIRA0001/FILE0002"), "c.txt", None)
        .unwrap();
    assert_eq!(m.sent("a").len(), 1, "only the last one was sent");
    // The trash and the root cannot be renamed.
    assert!(writable(&fs).rename(Path::new("/"), "x", None).is_err());
}

/// A rename keeps the attributes' JSON and replaces only `n`. The handle does not change, and it is
/// reflected into the tree immediately. A rename that differs only in case goes through as a
/// different name.
#[test]
fn rename_keeps_other_attributes() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    writable(&fs)
        .rename(Path::new("/FILE0001"), "A.txt", None)
        .unwrap();
    let sent = m.sent("a");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["n"], FILE_A);
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let attributes = decrypt_at(sent[0]["at"].as_str().unwrap(), &key);
    assert_eq!(attributes["n"], "A.txt");
    assert_eq!(attributes["c"], fingerprint(1_700_000_500), "c remains");
    assert_eq!(attributes["lbl"], 2, "an unknown attribute also remains");

    // It can be looked up by the new name with the same path.
    assert_eq!(fs.get_item(Path::new("/FILE0001")).unwrap().name, "A.txt");
    m.assert_fetches();
}

// ─── Deletion ────────────────────────────────────────────────────────

/// A normal deletion is an `m` to the trash handle. It disappears from the listing and returns the
/// restore key (the canonical chain). `d` is not sent.
#[test]
fn delete_moves_to_rubbish() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    let trashed = writable(&fs)
        .delete_items(&[PathBuf::from("/FILE0001")], None, None, None, None)
        .unwrap();
    assert_eq!(trashed, [trashed_item("/FILE0001")]);
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0]["n"], FILE_A);
    assert_eq!(moves[0]["t"], RUBBISH);
    assert!(m.sent("d").is_empty());
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs"]);
    assert!(!fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// `remove_empty_dir` (#2029) is not provided (#2785). It returns `Unsupported` even for an empty
/// folder, and sends neither `d` nor `m` — both move everything beneath, so implementing it with
/// them would delete even a folder that has contents.
#[test]
fn remove_empty_dir_is_unsupported_and_sends_nothing() {
    let m = mega();
    let fs = fs_of(&m);
    let empty = Path::new("/DIRA0001/SUBC0003");
    assert!(list(&fs, "/DIRA0001/SUBC0003").is_empty());

    assert_eq!(
        writable(&fs).remove_empty_dir(empty).unwrap(),
        EmptyDirRemoval::Unsupported
    );
    assert!(m.sent("d").is_empty());
    assert!(m.sent("m").is_empty());
    assert!(fs.exists(empty));
}

#[test]
fn delete_partial_reports_what_was_deleted_before_a_failure() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = writable(&fs).delete_items_partial(
        &[PathBuf::from("/FILE0001"), PathBuf::from("/ZZZZZZZZ")],
        None,
        None,
        None,
        None,
    );
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.deleted, [PathBuf::from("/FILE0001")]);
    // Keys too only for what could be moved (if the key of a failed item were mixed in, Undo would
    // go to restore an item that does not exist).
    assert_eq!(outcome.trashed, [trashed_item("/FILE0001")]);
}

/// The key is not the input path but the canonical chain (#2756). Even when the last segment is a
/// name, the end of the key is a handle and what precedes it is the original parent. Copying the
/// input would make it impossible to extract the original parent and the node at restore time.
#[test]
fn delete_returns_canonical_key_for_a_name_path() {
    let m = mega();
    let fs = fs_of(&m);
    let trashed = writable(&fs)
        .delete_items(&[PathBuf::from("/DIRA0001/b.txt")], None, None, None, None)
        .unwrap();
    assert_eq!(
        trashed,
        [TrashedItem {
            src: PathBuf::from("/DIRA0001/b.txt"),
            trash: PathBuf::from("/DIRA0001/FILE0002"),
        }]
    );
    assert_eq!(m.sent("m")[0]["n"], FILE_B);
}

#[test]
fn delete_permanently_sends_d() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");

    writable(&fs)
        .delete_items_permanently(&[PathBuf::from("/DIRA0001")], None, None, None, None)
        .unwrap();
    let deletes = m.sent("d");
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0]["n"], DOCS_A);
    assert!(m.sent("m").is_empty(), "it is not moved to the trash");
    assert_eq!(names(&list(&fs, "/")), ["docs", "a.txt"]);
    // What is beneath also disappears from the tree together.
    assert!(!fs.exists(Path::new("/DIRA0001/FILE0002")));

    // The partial version is also a permanent deletion (it does not turn into a send to the trash).
    let (outcome, result) = writable(&fs).delete_items_permanently_partial(
        &[PathBuf::from("/FILE0001")],
        None,
        None,
        None,
        None,
    );
    result.unwrap();
    assert_eq!(outcome.deleted, [PathBuf::from("/FILE0001")]);
    assert!(
        outcome.trashed.is_empty(),
        "a permanent deletion returns no key"
    );
    assert_eq!(m.sent("d").len(), 2);
    assert!(m.sent("m").is_empty());
    m.assert_fetches();
}

// ─── Restoring from the trash (#2756) ────────────────────────────────
//
// The mock of `f` is a fixed response, so "delete → restore" cannot be written with a single mock
// (a restore fetches the tree again, so it would go back to the layout before the deletion). It
// returns a tree that has the items in the trash from the start, and passes directly the keys the
// deletion would have returned.

/// `sub` inside `docs`(A), and in the trash `a.txt` (originally directly under the root) and `b.txt`
/// (originally in `docs`(A)).
fn rubbish_nodes() -> Vec<Value> {
    vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(SUB, DOCS_A, "sub"),
        file(FILE_A, RUBBISH, "a.txt", 5),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ]
}

fn trashed_item(key: &str) -> TrashedItem {
    TrashedItem {
        src: PathBuf::from(key),
        trash: PathBuf::from(key),
    }
}

fn restore(
    fs: &MegaFileSystem,
    keys: &[&str],
    cancel: Option<&AtomicBool>,
) -> (TrashRestoreOutcome, Result<(), AppError>) {
    let items: Vec<TrashedItem> = keys.iter().map(|k| trashed_item(k)).collect();
    writable(fs).restore_trashed(&items, None, None, cancel)
}

/// It puts the item back with `m` to what precedes the key (the root if none) and reflects it into
/// the tree as well (it appears in the listing without a re-fetch).
#[test]
fn restore_moves_back_to_original_parent() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001", "/DIRA0001/FILE0002"], None);
    result.unwrap();
    assert_eq!(
        outcome.restored,
        [
            PathBuf::from("/FILE0001"),
            PathBuf::from("/DIRA0001/FILE0002")
        ]
    );
    assert!(outcome.gone.is_empty());
    let moves = m.sent("m");
    assert_eq!(moves.len(), 2);
    assert_eq!(
        (&moves[0]["n"], &moves[0]["t"]),
        (&json!(FILE_A), &json!(ROOT))
    );
    assert_eq!(
        (&moves[1]["n"], &moves[1]["t"]),
        (&json!(FILE_B), &json!(DOCS_A))
    );
    assert_eq!(names(&list(&fs, "/")), ["docs", "a.txt"]);
    assert_eq!(names(&list(&fs, "/DIRA0001")), ["sub", "b.txt"]);
    m.assert_fetches();
}

/// A restore checks after catching up with `sc` even within the interval. With an old tree at hand,
/// a same name that another client created in the original place would be missed (the server does
/// not refuse, so they would line up). `f` is not fetched again.
#[test]
fn restore_catches_up_before_checking() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    m.push_sc(sc_batch(
        json!([{"a": "t", "t": {"f": [file(FILE_B2, ROOT, "a.txt", 9)]}}]),
        "sn-2",
    ));
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
    // A strict check pulls until it receives `w` (the marker of having caught up).
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// A normal access pulls the whole continuation of `ir: 1` and regards a response without `ir` as
/// drained (it does not wait for `w`).
#[test]
fn sc_continues_while_incomplete() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    m.push_sc(
        json!({"a": [{"a": "t", "t": {"f": [folder("ELSE0001", ROOT, "first")]}}], "ir": 1, "sn": "sn-2"})
            .to_string(),
    );
    m.push_sc(sc_batch(
        json!([{"a": "t", "t": {"f": [folder("ELSE0002", ROOT, "second")]}}]),
        "sn-3",
    ));
    assert_eq!(
        names(&list(&fs, "/")),
        ["docs", "docs", "a.txt", "first", "second"]
    );
    assert_eq!(m.sc_queries(), ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// When it cannot be drained even after pulling up to the limit, a normal access goes on with what
/// was applied (`f` is not sent), and a strict check (right before a restore) fetches again with
/// `f`.
#[test]
fn unsettled_sc_falls_back_to_full_fetch_only_when_strict() {
    let endless = |m: &Mega| {
        for i in 0..MAX_SC_ROUNDS {
            m.push_sc(json!({"a": [], "ir": 1, "sn": format!("sn-x{i}")}).to_string());
        }
    };
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(1), standard);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    endless(&m);
    list(&fs, "/");
    assert_eq!(m.sc_queries().len(), MAX_SC_ROUNDS as usize);
    m.assert_fetches();

    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(2), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    endless(&m);
    restore(&fs, &["/FILE0001"], None).1.unwrap();
    m.assert_fetches();
}

/// If `sc` fails in the catch-up before a restore, it fetches again with `f` even within the TTL
/// (it does not check against the tree at hand).
#[test]
fn restore_refetches_when_sc_fails() {
    let m = Mega::with_fetch_count(&rubbish_nodes(), Some(2), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    m.push_sc("-1");
    restore(&fs, &["/FILE0001"], None).1.unwrap();
    m.assert_fetches();
}

/// If the original parent has a different node with the same name, `AlreadyExists` without sending
/// `m`. The record is kept (not made `gone`).
#[test]
fn restore_refuses_name_conflict() {
    let mut nodes = rubbish_nodes();
    nodes.push(file(FILE_B2, ROOT, "a.txt", 9));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// While the original parent is still in the trash it is not restored, and the record is kept (it can
/// be restored with `Z` after the parent is restored).
#[test]
fn restore_waits_for_trashed_parent() {
    let nodes = vec![
        folder(DOCS_A, RUBBISH, "docs"),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// What can no longer be restored (the node also disappeared from the trash, the original parent is
/// gone, or it is in a different place outside the trash) is `gone`. Unless it is removed from the
/// records, the same record squats at the top of Undo and older history cannot be reached.
#[test]
fn restore_reports_unrestorable_as_gone() {
    let nodes = vec![
        folder(SUB, ROOT, "sub"),
        folder(DOCS_B, VAULT, "docs"),
        file(FILE_A, RUBBISH, "a.txt", 5),
        file(FILE_B, SUB, "b.txt", 3),
        file(FILE_B2, RUBBISH, "b.txt", 4),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let keys = [
        "/ZZZZZZZZ",          // the node does not exist
        "/DIRA0001/FILE0001", // the original parent (DIRA0001) does not exist
        "/DIRA0001/FILE0002", // it is in a different place outside the trash (sub)
        "/DIRB0002/FILE0003", // the original parent was moved to the Vault, not the trash (waiting will not bring it back)
    ];
    let (outcome, result) = restore(&fs, &keys, None);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert!(outcome.restored.is_empty());
    assert_eq!(
        outcome.gone,
        keys.iter().map(PathBuf::from).collect::<Vec<_>>()
    );
    assert!(m.sent("m").is_empty());
}

/// Even if the node is not directly under the trash but under a folder inside the trash (moved by
/// the web version, etc.), it is put back to the original parent.
#[test]
fn restore_from_a_folder_inside_the_rubbish_bin() {
    let nodes = vec![
        folder(DOCS_A, ROOT, "docs"),
        folder(DOCS_B, RUBBISH, "other"),
        file(FILE_B, DOCS_B, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    result.unwrap();
    assert_eq!(outcome.restored, [PathBuf::from("/DIRA0001/FILE0002")]);
    let moves = m.sent("m");
    assert_eq!(
        (&moves[0]["n"], &moves[0]["t"]),
        (&json!(FILE_B), &json!(DOCS_A))
    );
}

/// A child that is in the trash together with its parent (directly under the parent) is not "already
/// restored" but waiting for the parent. If the order of the judgment (looking first at whether it
/// is under the trash) were swapped, something not restored would be reported as a success and the
/// record moved to Redo.
#[test]
fn restore_child_still_under_its_trashed_parent_waits() {
    let nodes = vec![
        folder(DOCS_A, RUBBISH, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// If, after being restored to the original parent from outside, it was moved to the Vault together
/// with its parent, it is not reported as a success (it does not appear in the listing and `Y`
/// cannot resolve it).
#[test]
fn restore_back_under_a_parent_moved_out_of_cloud_drive_is_gone() {
    let nodes = vec![
        folder(DOCS_A, VAULT, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "{result:?}"
    );
    assert_eq!(outcome.gone, [PathBuf::from("/DIRA0001/FILE0002")]);
    assert!(outcome.restored.is_empty());
}

/// If the original parent (or its ancestor) was moved to another level within the Cloud Drive, it is
/// not restored and the record is kept (PR#2770 review P2). `m` is addressed to the parent's handle
/// so it could be restored, but the history holds only the key's old chain, and the following `Y`
/// cannot resolve it.
#[test]
fn restore_refuses_when_the_original_parent_has_moved() {
    let nodes = vec![
        folder(DOCS_B, ROOT, "other"),
        folder(DOCS_A, DOCS_B, "docs"),
        file(FILE_B, RUBBISH, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::MegaError(_))), "{result:?}");
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

/// If, after being restored from outside, it was moved to another level together with its parent, it
/// is not reported as a success (`Y` cannot resolve the key's original path).
#[test]
fn restore_back_under_a_moved_parent_is_gone() {
    let nodes = vec![
        folder(DOCS_B, ROOT, "other"),
        folder(DOCS_A, DOCS_B, "docs"),
        file(FILE_B, DOCS_A, "b.txt", 3),
    ];
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/DIRA0001/FILE0002"], None);
    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "{result:?}"
    );
    assert_eq!(outcome.gone, [PathBuf::from("/DIRA0001/FILE0002")]);
    assert!(m.sent("m").is_empty());
}

/// If the shape of the key is broken (a segment that is not a handle, or empty), it is `InvalidPath`
/// and is not made `gone` (it has not been established that it "can no longer be restored").
#[test]
fn restore_rejects_malformed_key_without_gone() {
    let m = Mega::new(&rubbish_nodes(), standard);
    let fs = fs_of(&m);
    for key in ["/", "/not a handle"] {
        let (outcome, result) = restore(&fs, &[key], None);
        assert!(
            matches!(result, Err(AppError::InvalidPath(_))),
            "{key}: {result:?}"
        );
        assert_eq!(outcome, TrashRestoreOutcome::default());
    }
    assert!(m.sent("m").is_empty());
}

/// If it is already directly under the original parent (restored from outside), it is treated as a
/// success and `m` is not sent.
#[test]
fn restore_treats_already_back_as_success() {
    let m = Mega::new(&tree_nodes(), standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001"], None);
    result.unwrap();
    assert_eq!(outcome.restored, [PathBuf::from("/FILE0001")]);
    assert!(m.sent("m").is_empty());
}

/// Even on failure it continues with the rest and returns the first failure. If canceled, it does
/// not process the rest.
#[test]
fn restore_continues_past_failure_and_stops_on_cancel() {
    let mut nodes = rubbish_nodes();
    nodes.push(file(FILE_B2, ROOT, "a.txt", 9));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = restore(&fs, &["/FILE0001", "/DIRA0001/FILE0002"], None);
    assert!(matches!(result, Err(AppError::AlreadyExists(_))));
    assert_eq!(outcome.restored, [PathBuf::from("/DIRA0001/FILE0002")]);

    let m = Mega::new(&rubbish_nodes(), standard);
    let fs = fs_of(&m);
    let cancel = AtomicBool::new(true);
    let (outcome, result) = restore(&fs, &["/FILE0001"], Some(&cancel));
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(outcome, TrashRestoreOutcome::default());
    assert!(m.sent("m").is_empty());
}

// ─── Move ────────────────────────────────────────────────────────────

/// A move onto oneself or into one's own subtree is rejected before the API is sent.
#[test]
fn move_into_own_descendant_is_rejected_before_api() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, into_descendant) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001",
        "/DIRA0001/SUBC0003",
        None,
    );
    assert!(matches!(into_descendant, Err(AppError::InvalidPath(_))));
    let (_, into_itself) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001",
        "/DIRA0001",
        None,
    );
    assert!(matches!(into_itself, Err(AppError::InvalidPath(_))));
    // Moving into the same parent under the same name (an overwrite onto oneself) is also rejected.
    let (_, onto_itself) = move_with(&fs, OverwriteChoice::Overwrite, "/FILE0001", "/", None);
    assert!(matches!(onto_itself, Err(AppError::InvalidPath(_))));
    assert!(m.sent("m").is_empty() && m.sent("a").is_empty());
}

/// If the destination has the same name, it is left to the conflict UI, and on Cancel the API is not
/// sent. Skip does nothing and succeeds (it is not included among the items sent).
#[test]
fn move_rejects_existing_name_at_destination() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, cancelled) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    assert!(matches!(cancelled, Err(AppError::OperationCancelled)));
    assert!(m.sent("m").is_empty());

    let (outcome, skipped) = move_with(
        &fs,
        OverwriteChoice::Skip,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    skipped.unwrap();
    assert!(m.sent("m").is_empty());
    assert!(fs.exists(Path::new("/DIRA0001/FILE0002")));
    assert!(outcome.dests.is_empty());
}

/// A skip carries the source path as submitted, because the conflict name is the node's current one,
/// which may differ from the name the job submitted (a renamed clipboard source); the job layer
/// attributes the skip to the item by that path (#3420).
#[test]
fn a_skip_records_the_source_path() {
    let m = mega();
    let fs = fs_of(&m);
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_, result) = fs.as_writable().unwrap().move_items_partial(
        &[PathBuf::from("/DIRA0001/FILE0002")],
        None,
        None,
        Path::new("/DIRB0002"),
        None,
        &mut conflict,
        None,
        None,
    );
    result.unwrap();
    assert_eq!(
        conflict.skipped(),
        [(
            "b.txt".to_string(),
            Some(PathBuf::from("/DIRA0001/FILE0002"))
        )]
    );
}

/// An overwrite goes in the order "land first, then move the old destination to the trash". If a
/// folder is involved, it is unsupported.
#[test]
fn move_overwrite_lands_first_then_trashes_the_old_destination() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    let moves = m.sent("m");
    assert_eq!(moves.len(), 2);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_B), Some(DOCS_B))
    );
    assert_eq!(
        (moves[1]["n"].as_str(), moves[1]["t"].as_str()),
        (Some(FILE_B2), Some(RUBBISH))
    );
    let after = list(&fs, "/DIRB0002");
    assert_eq!(names(&after), ["b.txt"]);
    assert_eq!(after[0].path, PathBuf::from("/DIRB0002/FILE0002"));
}

/// "Keep both" chooses a free name. The name is set with `a` after `m`.
#[test]
fn move_keep_both_picks_a_free_name() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(m.sent("m").len(), 1);
    let renames = m.sent("a");
    assert_eq!(renames.len(), 1);
    let key = unpack_file_key(&file_packed(FILE_B)).aes_key;
    let name = decrypt_at(renames[0]["at"].as_str().unwrap(), &key)["n"].clone();
    assert_eq!(name, "b~1.txt");
    assert_eq!(names(&list(&fs, "/DIRB0002")), ["b.txt", "b~1.txt"]);
}

#[test]
fn move_updates_tree() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let (_, result) = move_with(&fs, OverwriteChoice::Cancel, "/FILE0001", "/DIRA0001", None);
    result.unwrap();
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_A), Some(DOCS_A))
    );
    assert!(
        m.sent("a").is_empty(),
        "if the name is the same, no attributes are sent"
    );
    assert_eq!(names(&list(&fs, "/")), ["docs", "docs"]);
    assert!(names(&list(&fs, "/DIRA0001")).contains(&"a.txt".to_string()));
    assert!(fs.exists(Path::new("/DIRA0001/FILE0001")));
    assert!(!fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// If the name claimed at the destination (a gathering move) differs, it renames after the move.
/// Within the same parent, `m` is not sent and only the rename is done.
#[test]
fn move_with_a_different_destination_name_renames() {
    let m = mega();
    let fs = fs_of(&m);
    let dest_names = [Some("moved.txt".to_string())];
    let (_, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRA0001",
        Some(&dest_names),
    );
    result.unwrap();
    assert_eq!(m.sent("m").len(), 1);
    assert_eq!(m.sent("a").len(), 1);
    assert_eq!(
        fs.get_item(Path::new("/DIRA0001/FILE0001")).unwrap().name,
        "moved.txt"
    );

    let (_, same_parent) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRA0001",
        Some(&[Some("z.txt".to_string())]),
    );
    same_parent.unwrap();
    assert_eq!(
        m.sent("m").len(),
        1,
        "within the same parent, m does not increase"
    );
    assert_eq!(m.sent("a").len(), 2);
}

/// A move returns the actual destination as `/<destination's chain>/<original handle>` (#2755). `m`
/// does not change the handle, so the tag following builds the destination key from this chain. If
/// it returned empty, the destination key could not be decided and the tag would remain at the old
/// key.
#[test]
fn move_reports_the_landing_as_the_destination_chain_with_the_same_handle() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/SUBC0003",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(
        outcome.dests,
        vec![TransferDest {
            src: PathBuf::from("/DIRA0001/SUBC0003"),
            dest: PathBuf::from("/DIRB0002/SUBC0003"),
            overwrote: false,
        }]
    );
    // The actual destination reported can be looked up as is (it is not a path built from a name).
    assert_eq!(
        fs.get_item(Path::new("/DIRB0002/SUBC0003")).unwrap().name,
        "sub"
    );
}

/// Even when the last segment of the destination resolved **by name**, the actual destination is
/// returned as the chain of handles in the tree. An 8-character name (`Document`) has the same shape
/// as a handle, so copying the caller's spelling would make the tag following mistake a chain that
/// does not exist (`/DIRB0002/Document/FILE0001`) for a real one.
#[test]
fn move_reports_the_tree_chain_even_if_the_destination_was_named() {
    let mut nodes = tree_nodes();
    nodes.push(folder("DOCU0004", DOCS_B, "Document"));
    let m = Mega::new(&nodes, standard);
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRB0002/Document",
        None,
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(
        outcome.dests[0].dest,
        PathBuf::from("/DIRB0002/DOCU0004/FILE0001")
    );
}

/// The non-partial version (`move_items`) also returns the same actual destination. If only one were
/// empty, the following would split depending on the route called.
#[test]
fn move_items_returns_the_same_landing_as_the_partial_version() {
    let m = mega();
    let fs = fs_of(&m);
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    let dests = writable(&fs)
        .move_items(
            &[PathBuf::from("/FILE0001")],
            None,
            None,
            Path::new("/DIRA0001"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        dests,
        vec![TransferDest {
            src: PathBuf::from("/FILE0001"),
            dest: PathBuf::from("/DIRA0001/FILE0001"),
            overwrote: false,
        }]
    );
}

/// A move that overwrote sets `overwrote` (the job layer treats it as an overwrite and does not make
/// the record reversible).
#[test]
fn move_overwrite_reports_overwrote() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(outcome.dests[0].dest, PathBuf::from("/DIRB0002/FILE0002"));
    assert!(outcome.dests[0].overwrote);
}

/// A move within the same parent (a rename only) does not change the chain. The actual destination
/// is the same path as the source.
#[test]
fn move_into_the_same_parent_reports_an_unchanged_chain() {
    let m = mega();
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/DIRA0001/FILE0002",
        "/DIRA0001",
        Some(&[Some("z.txt".to_string())]),
    );
    result.unwrap();
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(outcome.dests[0].dest, PathBuf::from("/DIRA0001/FILE0002"));
}

/// Even if the rename after landing fails, the item that landed is included in the results. The item
/// is already at the destination, and if it were dropped the tag would be left behind at the
/// pre-move key.
#[test]
fn move_reports_the_landing_even_if_the_rename_after_it_fails() {
    let m = Mega::new(&tree_nodes(), |command, url| {
        match command["a"].as_str()? {
            // EACCESS. A failure that is not a target of retry.
            "a" => Some("[-11]".to_string()),
            _ => standard(command, url),
        }
    });
    let fs = fs_of(&m);
    let (outcome, result) = move_with(
        &fs,
        OverwriteChoice::Cancel,
        "/FILE0001",
        "/DIRA0001",
        Some(&[Some("moved.txt".to_string())]),
    );
    assert!(result.is_err(), "a rename failure is reported");
    assert_eq!(m.sent("m").len(), 1);
    assert_eq!(
        outcome.dests,
        vec![TransferDest {
            src: PathBuf::from("/FILE0001"),
            dest: PathBuf::from("/DIRA0001/FILE0001"),
            overwrote: false,
        }]
    );
}

// ─── Copy ────────────────────────────────────────────────────────────

/// A server-side copy of a file re-wraps **the same node key** with the master key and re-encrypts
/// the attributes with the same key.
#[test]
fn copy_file_server_side_rewraps_key() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let (outcome, result) = copy_with(&fs, OverwriteChoice::Cancel, "/FILE0001", "/DIRA0001", None);
    result.unwrap();
    assert_eq!(
        outcome.server_copied,
        Some(vec![PathBuf::from("/FILE0001")])
    );

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    let nodes = puts[0]["n"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["h"], FILE_A);
    assert_eq!(nodes[0]["t"], 0);
    assert!(nodes[0].get("p").is_none(), "no p is attached to the top");
    let wrapped = unwrap_key(nodes[0]["k"].as_str().unwrap());
    assert_eq!(
        wrapped,
        file_packed(FILE_A).to_vec(),
        "still the original 32-byte node key"
    );
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let attributes = decrypt_at(nodes[0]["a"].as_str().unwrap(), &key);
    assert_eq!(attributes["n"], "a.txt");
    assert_eq!(attributes["lbl"], 2, "the attributes are inherited");

    // The copy appears at the destination without a re-fetch, and the source remains.
    let copied = list(&fs, "/DIRA0001");
    assert!(
        copied
            .iter()
            .any(|i| i.name == "a.txt" && i.path.to_string_lossy() == format!("/DIRA0001/{NEW0}"))
    );
    assert!(fs.exists(Path::new("/FILE0001")));
    m.assert_fetches();
}

/// A folder is lined up in a single `p` together with everything beneath it. A parent comes before
/// its children, and the elements beneath hold the original parent's handle in `p`. A folder gets a
/// new random key (the original key is not reused).
#[test]
fn copy_folder_sends_children_in_one_p() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = copy_with(&fs, OverwriteChoice::Cancel, "/DIRA0001", "/DIRB0002", None);
    result.unwrap();

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1, "p only once");
    assert_eq!(puts[0]["t"], DOCS_B);
    let nodes = puts[0]["n"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0]["h"], DOCS_A);
    assert!(nodes[0].get("p").is_none());
    for child in &nodes[1..] {
        assert_eq!(
            child["p"], DOCS_A,
            "the elements beneath hold the original parent's handle"
        );
    }
    let by_handle = |h: &str| nodes.iter().find(|n| n["h"] == h).unwrap();

    // The folder has a new key, and the attributes are also encrypted with that key.
    let top_key: [u8; 16] = unwrap_key(by_handle(DOCS_A)["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    assert_ne!(top_key, folder_key(DOCS_A), "the key is not reused");
    assert_eq!(
        decrypt_at(by_handle(DOCS_A)["a"].as_str().unwrap(), &top_key)["n"],
        "docs"
    );
    let sub_key: [u8; 16] = unwrap_key(by_handle(SUB)["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    assert_eq!(
        decrypt_at(by_handle(SUB)["a"].as_str().unwrap(), &sub_key)["n"],
        "sub"
    );
    // The file keeps the original node key.
    assert_eq!(by_handle(FILE_B)["t"], 0);
    assert_eq!(
        unwrap_key(by_handle(FILE_B)["k"].as_str().unwrap()),
        file_packed(FILE_B).to_vec()
    );

    // The hierarchy of the new nodes in the response appears in the tree.
    let top = list(&fs, "/DIRB0002")
        .into_iter()
        .find(|i| i.name == "docs")
        .unwrap();
    assert_eq!(top.path, PathBuf::from(format!("/DIRB0002/{NEW0}")));
    assert_eq!(
        names(&list(&fs, &top.path.to_string_lossy())),
        ["sub", "b.txt"]
    );
}

#[test]
fn copy_into_own_descendant_is_rejected() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001",
        "/DIRA0001/SUBC0003",
        None,
    );
    assert!(matches!(result, Err(AppError::InvalidPath(_))));
    let (_, result) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001",
        "/DIRA0001",
        None,
    );
    assert!(matches!(result, Err(AppError::InvalidPath(_))));
    assert!(m.sent("p").is_empty());
}

/// Copy conflicts: "keep both" uses a free name, and an overwrite lands first and then sends the old
/// destination to the trash.
#[test]
fn copy_conflict_resolutions() {
    let m = mega();
    let fs = fs_of(&m);
    let (_, kept) = copy_with(
        &fs,
        OverwriteChoice::KeepBoth,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    kept.unwrap();
    let puts = m.sent("p");
    let key = unpack_file_key(&file_packed(FILE_B)).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "b~1.txt"
    );

    let m = mega();
    let fs = fs_of(&m);
    let (_, overwritten) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRA0001/FILE0002",
        "/DIRB0002",
        None,
    );
    overwritten.unwrap();
    assert_eq!(m.sent("p").len(), 1);
    let moves = m.sent("m");
    assert_eq!(moves.len(), 1);
    assert_eq!(
        (moves[0]["n"].as_str(), moves[0]["t"].as_str()),
        (Some(FILE_B2), Some(RUBBISH))
    );
    assert_eq!(names(&list(&fs, "/DIRB0002")), ["b.txt"]);

    // An overwrite involving a folder is unsupported (it would delete the existing contents along
    // with it).
    let (_, folder) = copy_with(
        &fs,
        OverwriteChoice::Overwrite,
        "/DIRB0002",
        "/DIRA0001",
        Some(&[Some("sub".to_string())]),
    );
    assert!(matches!(folder, Err(AppError::OverwriteUnsupported(_))));
}

#[test]
fn duplicate_item_copies_under_a_new_name() {
    let m = mega();
    let fs = fs_of(&m);
    let (created, result) = writable(&fs).duplicate_item(
        Path::new("/FILE0001"),
        Path::new("/DIRA0001"),
        "copy.txt",
        None,
        None,
    );
    result.unwrap();
    assert_eq!(created, Some(PathBuf::from(format!("/DIRA0001/{NEW0}"))));
    let key = unpack_file_key(&file_packed(FILE_A)).aes_key;
    let puts = m.sent("p");
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "copy.txt"
    );

    // If the same name exists, nothing is created. It cannot be duplicated into its own subtree.
    let (none, exists) = writable(&fs).duplicate_item(
        Path::new("/FILE0001"),
        Path::new("/DIRA0001"),
        "copy.txt",
        None,
        None,
    );
    assert!(none.is_none() && matches!(exists, Err(AppError::AlreadyExists(_))));
    let (none, nested) = writable(&fs).duplicate_item(
        Path::new("/DIRA0001"),
        Path::new("/DIRA0001/SUBC0003"),
        "x",
        None,
        None,
    );
    assert!(none.is_none() && matches!(nested, Err(AppError::InvalidPath(_))));
    assert_eq!(m.sent("p").len(), 1);
}

// ─── Resolving existing items and writing ────────────────────────────

/// When several have the same name, the first. `None` if none (also when the destination folder does
/// not exist).
#[test]
fn resolve_existing_returns_first_match_or_none() {
    let m = mega();
    let fs = fs_of(&m);
    let w = writable(&fs);
    assert_eq!(
        w.resolve_existing(Path::new("/"), "docs").unwrap(),
        Some(PathBuf::from("/DIRA0001"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("/DIRB0002"), "b.txt").unwrap(),
        Some(PathBuf::from("/DIRB0002/FILE0003"))
    );
    assert_eq!(
        w.resolve_existing(Path::new("/"), "Docs").unwrap(),
        None,
        "case is distinguished"
    );
    assert_eq!(w.resolve_existing(Path::new("/"), "nope").unwrap(), None);
    assert_eq!(
        w.resolve_existing(Path::new("/ZZZZZZZZ"), "docs").unwrap(),
        None
    );
}

/// Only a file is answered (#3423): MEGA lets a file and a folder share a name.
#[test]
fn resolve_existing_file_passes_over_folders() {
    let m = mega();
    let fs = fs_of(&m);
    let w = writable(&fs);
    assert_eq!(
        w.resolve_existing_file(Path::new("/"), "docs").unwrap(),
        None
    );
    assert_eq!(
        w.resolve_existing_file(Path::new("/DIRB0002"), "b.txt")
            .unwrap(),
        Some(PathBuf::from("/DIRB0002/FILE0003"))
    );
}

fn mock_chunk(m: &mut Mega, offset: u64) -> mockito::Mock {
    m.server
        .mock("POST", format!("/ul/{offset}").as_str())
        .with_body(TOKEN)
        .expect(1)
        .create()
}

/// The parent's chain + a new name is a new creation. `p` is sent only at `flush`, and `ov` is not
/// attached.
#[test]
fn open_write_new_name_creates_under_parent() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let mut writer = writable(&fs)
        .open_write(Path::new("/DIRA0001/new.bin"), Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    assert!(m.sent("p").is_empty(), "nothing is created before flush");
    writer.flush().unwrap();
    chunk.assert();

    let uploads = m.sent("u");
    assert_eq!(uploads[0]["s"], 5);
    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], DOCS_A);
    assert!(puts[0]["n"][0].get("ov").is_none());
    let packed: [u8; 32] = unwrap_key(puts[0]["n"][0]["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    let key = unpack_file_key(&packed).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "new.bin"
    );

    assert!(names(&list(&fs, "/DIRA0001")).contains(&"new.bin".to_string()));
    m.assert_fetches();
}

/// Pointing at the handle of an existing file is an overwrite: the old handle goes in `ov`, and the
/// parent and name stay those of the old node. After completion the old node disappears from the
/// tree and the new node appears. A folder cannot be written.
#[test]
fn open_write_existing_handle_overwrites_with_ov() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/");

    let mut writer = writable(&fs)
        .open_write(Path::new("/FILE0001"), Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    let puts = m.sent("p");
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["t"], ROOT);
    assert_eq!(puts[0]["n"][0]["ov"], FILE_A);
    let packed: [u8; 32] = unwrap_key(puts[0]["n"][0]["k"].as_str().unwrap())
        .try_into()
        .unwrap();
    let key = unpack_file_key(&packed).aes_key;
    assert_eq!(
        decrypt_at(puts[0]["n"][0]["a"].as_str().unwrap(), &key)["n"],
        "a.txt"
    );

    // The old node disappears from the listing, but a path with the old handle points at the
    // successor (the new node).
    assert_eq!(
        fs.get_item(Path::new("/FILE0001")).unwrap().path,
        PathBuf::from(format!("/{NEW0}"))
    );
    let items = list(&fs, "/");
    assert_eq!(names(&items), ["docs", "docs", "a.txt"]);
    assert_eq!(items[2].path, PathBuf::from(format!("/{NEW0}")));
    m.assert_fetches();

    assert!(matches!(
        writable(&fs).open_write(Path::new("/DIRA0001"), Some(1), None, None),
        Err(AppError::InvalidPath(_))
    ));
}

/// The job layer composes the destination of a new file as `the parent's chain/name`, and uses the
/// same path after the write for verification and Undo (PR#2754 review P2). After `flush`, that path
/// points at the new node.
#[test]
fn copy_target_path_resolves_after_upload() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");

    let target = Path::new("/DIRA0001/a.txt");
    assert!(!fs.exists(target), "it does not exist before the write");
    let mut writer = writable(&fs)
        .open_write(target, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    let item = fs.get_item(target).unwrap();
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.path, PathBuf::from(format!("/DIRA0001/{NEW0}")));
    assert!(fs.exists(target));
    m.assert_fetches();
}

/// An overwrite (`ov`) makes the old handle disappear, but the path from before the write keeps
/// pointing at the new node. Writing once more to the same old path becomes an overwrite onto the new
/// node (`ov` is the new handle), not a new creation under another name (the second and later
/// write-backs of a remote edit).
#[test]
fn overwrite_then_old_path_points_to_the_new_node() {
    // The real server assigns a new handle on every overwrite (NEW00001 the second time).
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), move |command, url| {
        let body = standard(command, url)?;
        if command["a"] == "p" && calls.fetch_add(1, Ordering::SeqCst) == 1 {
            return Some(body.replace(NEW0, "NEW00001"));
        }
        Some(body)
    });
    let chunk = m
        .server
        .mock("POST", "/ul/0")
        .with_body(TOKEN)
        .expect(2)
        .create();
    let fs = fs_of(&m);
    list(&fs, "/");

    let old = Path::new("/FILE0001");
    for _ in 0..2 {
        let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
        writer.write_all(b"hello").unwrap();
        writer.flush().unwrap();
    }
    chunk.assert();

    let item = fs.get_item(old).unwrap();
    assert_eq!(item.name, "a.txt");
    assert_eq!(
        item.path,
        PathBuf::from("/NEW00001"),
        "follow the chain to the latest"
    );

    let puts = m.sent("p");
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0]["n"][0]["ov"], FILE_A);
    assert_eq!(
        puts[1]["n"][0]["ov"], NEW0,
        "the second time is an overwrite onto the new handle (not a new creation)"
    );
}

/// Even when the echo of an overwrite (the measured shape: the `d` (m:1) of the old node, and the `t`
/// of `f2`, the version that made the new node plus the old node a child of the new node) is taken in
/// through `sc`, the path from before the write (the old handle) keeps pointing at the new node. The
/// old node of the version has the new file as its parent, so it does not hit the direct match of
/// the old handle (being a child of the parent).
#[test]
fn overwrite_echo_keeps_the_old_path_resolvable() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m).with_poll_interval(Duration::ZERO);
    list(&fs, "/");
    let old = Path::new("/FILE0001");
    let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();

    m.push_sc(sc_batch(
        json!([
            {"a": "d", "n": FILE_A, "m": 1, "v": 1},
            {"a": "t", "t": {
                "f": [file(NEW0, ROOT, "a.txt", 5)],
                "f2": [file(FILE_A, NEW0, "a.txt", 5)],
            }},
        ]),
        "sn-2",
    ));
    let item = fs.get_item(old).unwrap();
    assert_eq!(item.path, PathBuf::from(format!("/{NEW0}")));
    assert_eq!(
        names(&list(&fs, "/")),
        ["docs", "docs", "a.txt"],
        "versions do not line up"
    );
    // An access in the middle of the write also pulls at interval 0, so look only at the two times
    // after the echo was taken in.
    let queries = m.sc_queries();
    assert_eq!(queries[queries.len() - 2..], ["sn-1", "sn-2"]);
    m.assert_fetches();
}

/// The successor table is not lost on a tree re-fetch via the fallback route (`-6` of `sc`).
#[test]
fn successors_survive_tree_refetch() {
    // The server's `f` returns the state after the overwrite (no old node, with the new node).
    let mut after = tree_nodes();
    after.retain(|n| n["h"] != FILE_A);
    after.push(file(NEW0, ROOT, "a.txt", 1));
    let mut m = Mega::new(&after, standard);
    let chunk = mock_chunk(&mut m, 0);
    let mut fs = fs_of(&m);
    list(&fs, "/");
    // Return to the state before the overwrite (add the old node by hand).
    let before = file(FILE_A, ROOT, "a.txt", 5);
    let session = fs.session().unwrap();
    lock(&fs.tree)
        .as_mut()
        .unwrap()
        .insert_raw_nodes(&[RawNode::from_value(&before).unwrap()], &session);

    let old = Path::new("/FILE0001");
    let mut writer = writable(&fs).open_write(old, Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    chunk.assert();
    assert_eq!(m.sent("p")[0]["n"][0]["ov"], FILE_A);

    // `sn` is too old: the next access fetches `f` again (the new tree does not know the
    // successors).
    fs.poll_interval = Duration::ZERO;
    m.push_sc("-6");
    let fetches_before = m.sent("f").len();
    let item = fs.get_item(old).unwrap();
    assert!(m.sent("f").len() > fetches_before, "a re-fetch happened");
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.path, PathBuf::from(format!("/{NEW0}")));
}

// ─── Reading ─────────────────────────────────────────────────────────

/// Downloads an encrypted file and reads it as plaintext (a whole read checks the MAC). A range read
/// is only the beginning.
#[test]
fn open_read_returns_plaintext() {
    let data = b"hello".to_vec();
    let key = [7u8; 16];
    let nonce = [9u8; 8];
    let meta = condense_macs(&[chunk_mac(&key, &nonce, &data)], &key);
    let packed = pack_file_key(&key, &nonce, &meta);
    let mut nodes = tree_nodes();
    nodes.push(file_with("FILE0009", ROOT, "h.txt", 5, packed, None));
    let mut cipher = data.clone();
    aes_ctr_apply(&key, &nonce, 0, &mut cipher);

    let mut m = Mega::new(&nodes, |command, url| {
        (command["a"] == "g").then(|| format!(r#"[{{"g":"{url}/dl","s":5}}]"#))
    });
    let whole = m
        .server
        .mock("GET", "/dl/0-4")
        .with_body(cipher.clone())
        .create();
    let ranged = m
        .server
        .mock("GET", "/dl/0-1")
        .with_body(&cipher[..2])
        .create();
    let fs = fs_of(&m);

    let mut text = Vec::new();
    fs.open_read(Path::new("/FILE0009"))
        .unwrap()
        .read_to_end(&mut text)
        .unwrap();
    assert_eq!(text, data);
    whole.assert();

    let mut head = Vec::new();
    fs.open_read_bounded(Path::new("/FILE0009"), 2, None)
        .unwrap()
        .read_to_end(&mut head)
        .unwrap();
    assert_eq!(head, b"he");
    ranged.assert();

    // A folder cannot be read.
    assert!(matches!(
        fs.open_read(Path::new("/DIRA0001")),
        Err(AppError::InvalidPath(_))
    ));
}

// ─── Identity of what landed (#2763) ─────────────────────────────────

/// A new write returns the chain of the new node from the composed path passed (`the parent's
/// chain/name`). It is removed once picked up.
/// Fails when: the handle the write created is not returned (a composed path or `None` is returned)
/// / it is returned a second time too.
#[test]
fn landed_identity_of_a_new_write_is_the_new_handle_chain() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let written = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    assert!(writable(&fs).reports_landed_identity());
    assert_eq!(
        writable(&fs).landed_identity(written),
        Some(PathBuf::from(format!("/{DOCS_A}/{NEW0}")))
    );
    assert_eq!(writable(&fs).landed_identity(written), None);
    m.assert_fetches();
}

/// An overwrite (`ov`) gets a new handle, so it returns the chain of the new node from the path with
/// the old handle.
/// Fails when: it returns the handle from before the overwrite as is.
#[test]
fn landed_identity_of_an_overwrite_is_the_successor() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/");
    let written = PathBuf::from(format!("/{FILE_A}"));

    let mut writer = writable(&fs)
        .open_write(&written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    assert_eq!(
        writable(&fs).landed_identity(&written),
        Some(PathBuf::from(format!("/{NEW0}")))
    );
}

/// A path not written on this thread is not looked up. `None` even for a name (an existing `b.txt`,
/// a handle-shaped name) or a chain of handles that really exists.
/// Fails when: it resolves to an existing node by name or by the tree though there is no record of a
/// write.
#[test]
fn landed_identity_without_a_write_is_none() {
    let m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let fs = fs_of(&m);
    list(&fs, "/");
    let w = writable(&fs);

    assert_eq!(w.landed_identity(Path::new("/DIRA0001/b.txt")), None);
    assert_eq!(w.landed_identity(Path::new("/DIRA0001/Document")), None);
    assert_eq!(
        w.landed_identity(&PathBuf::from(format!("/{DOCS_A}/{SUB}"))),
        None
    );
    m.assert_fetches();
}

/// Even if another thread starts writing to the same path, the landing of this thread's write is not
/// mixed up (self-review medium). Jobs in different lanes and a remote edit's write-back line up on
/// the same path.
/// Fails when: the catcher is held by the path alone, and a write that starts later replaces the
/// catcher of the earlier write.
#[test]
fn landed_identity_is_not_taken_over_by_a_write_on_another_thread() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let written = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(written, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();

    // Another thread opens a write to the same path (it does not finish writing).
    let other = std::thread::scope(|s| {
        s.spawn(|| {
            writable(&fs)
                .open_write(written, Some(5), None, None)
                .unwrap()
        })
        .join()
        .unwrap()
    });

    assert_eq!(
        writable(&fs).landed_identity(written),
        Some(PathBuf::from(format!("/{DOCS_A}/{NEW0}")))
    );
    // Dropping a write that has not finished tries to send, so discard it without sending.
    std::mem::forget(other);
}

/// If this thread's previous write was to a different path, the landing of the earlier write is not
/// looked up (one per thread).
/// Fails when: the catcher of the old write remains and can be looked up by the path alone.
#[test]
fn landed_identity_keeps_only_the_latest_write_of_the_thread() {
    let mut m = Mega::with_fetch_count(&tree_nodes(), Some(1), standard);
    let chunk = mock_chunk(&mut m, 0);
    let fs = fs_of(&m);
    list(&fs, "/DIRA0001");
    let first = Path::new("/DIRA0001/new.bin");

    let mut writer = writable(&fs)
        .open_write(first, Some(5), None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    drop(writer);
    chunk.assert();
    let next = writable(&fs)
        .open_write(Path::new("/DIRA0001/next.bin"), Some(5), None, None)
        .unwrap();

    assert_eq!(writable(&fs).landed_identity(first), None);
    std::mem::forget(next);
}

#[test]
fn landed_remains_carries_the_cause_as_a_nested_detail() {
    let cause = AppError::MegaError(ErrorDetail::key("error-detail-mega-no-rubbish-bin"));
    let err = landed_remains("HANDLE01", "error-detail-mega-landed-rename-failed", &cause);
    assert!(matches!(&err, AppError::Io(_)));
    // `AppError::Io` hands the detail carried by its `io::Error` to the catalog as `message`.
    let ErrorDetail::Localized { args: outer, .. } = err.as_detail() else {
        panic!("the Io detail collapsed into Raw");
    };
    let Some((_, ErrorDetail::Localized { key, args })) =
        outer.into_iter().find(|(name, _)| *name == "message")
    else {
        panic!("the wording collapsed into Raw");
    };
    let expected_key = "error-detail-mega-landed-rename-failed";
    assert_eq!(key, expected_key);
    assert!(args.contains(&("node", ErrorDetail::Raw("HANDLE01".to_string()))));
    let nested = args
        .iter()
        .find(|(name, _)| *name == "cause")
        .map(|(_, v)| v);
    // A flattened cause would be Raw text, which would print the raw key on screen.
    assert!(
        matches!(nested, Some(ErrorDetail::Localized { .. })),
        "{nested:?}"
    );
}

/// A node whose times a `SystemTime` cannot hold lists with no date, not a panic (#3415).
#[test]
fn node_times_past_system_time_are_no_date() {
    let node = MegaNode {
        handle: "FILE0009".to_string(),
        parent: None,
        kind: NodeKind::File,
        name: Some("late.txt".to_string()),
        size: 1,
        mtime: Some(99_999_999_999_999),
        created: 99_999_999_999_999,
        key: None,
        attributes: None,
    };
    assert_eq!(node_time(&node), None);
    let item = node_item(&node, PathBuf::from("/FILE0009"));
    assert_eq!(item.last_modified, None);
    assert_eq!(item.created, None);
}

// ─── The copy job to MEGA, run again (#3468) ─────────────────────────

/// A folder is copied to MEGA three times by the job, as a copy and its Redos do: with everything there,
/// with one file and one subfolder gone from the source, and with them back. Each time the results note
/// the new handle of exactly what arrived below the folder; the Redo tags by that alone.
/// Fails when: something gone is noted, something that arrived is not, or a landing is not its handle.
#[test]
fn copying_a_folder_again_notes_exactly_what_arrived() {
    use crate::application::job_manager::{JobManager, TransferBehavior};
    use crate::domain::file_system::TransferSource;
    use crate::tests::mocks::CapturingFileOperationNotifier;

    // Every node gets a handle of its own.
    let count = std::sync::atomic::AtomicUsize::new(0);
    let mut m = Mega::new(&tree_nodes(), move |command, url| {
        let answer = standard(command, url)?;
        if command["a"] != "p" {
            return Some(answer);
        }
        let n = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(answer.replace(NEW0, &format!("RUN{n:05}")))
    });
    let _chunk = m
        .server
        .mock("POST", "/ul/0")
        .with_body(TOKEN)
        .expect_at_least(1)
        .create();
    let fs: Arc<dyn FileSystem> = Arc::new(fs_of(&m));
    let local: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());

    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().join("Top");
    let write_all = || {
        std::fs::create_dir_all(top.join("In")).unwrap();
        for name in ["a.txt", "b.txt", "In\\c.txt"] {
            std::fs::write(top.join(name), "hello").unwrap();
        }
    };
    let mut seen = std::collections::HashSet::new();
    let mut copy = |dest_name: &str, want: &[&str]| {
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let jobs = JobManager::new(notifier.clone());
        jobs.request_copy_items(
            vec![TransferSource {
                dest_name: Some(dest_name.to_string()),
                ..TransferSource::all_from(vec![top.clone()], vec!["Top".to_string()], &local)
                    .remove(0)
            }],
            PathBuf::from("/DIRA0001"),
            fs.clone(),
            None,
            TransferBehavior::default(),
        );
        notifier.wait_for_completion_count(1);
        let info = notifier.transfer_undos.lock().unwrap()[0].clone().unwrap();
        assert_eq!(info.items.len(), 1, "{info:?}");
        let landed_top = &info.items[0].1;
        let noted = info.descendant_items.get(&top).cloned().unwrap_or_default();
        let mut names: Vec<String> = Vec::new();
        for child in &noted {
            let below = child.dest.strip_prefix(landed_top).expect("below the item");
            for handle in below.components() {
                let handle = handle.as_os_str().to_string_lossy();
                assert!(handle.starts_with("RUN"), "{child:?}");
            }
            assert!(seen.insert(child.dest.clone()), "a new handle: {child:?}");
            let src = child.src.strip_prefix(&top).unwrap();
            names.push(src.to_string_lossy().into_owned());
        }
        names.sort();
        assert_eq!(names, want);
    };
    write_all();
    let all = ["In", "In\\c.txt", "a.txt", "b.txt"];
    copy("one", &all);
    std::fs::remove_file(top.join("a.txt")).unwrap();
    std::fs::remove_dir_all(top.join("In")).unwrap();
    copy("two", &["b.txt"]);
    write_all();
    copy("three", &all);
}
