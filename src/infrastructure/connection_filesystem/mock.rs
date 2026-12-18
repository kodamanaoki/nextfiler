//! An in-memory connection provider for tests (#890).
//!
//! A minimal implementation for verifying the mechanisms of
//! [`ConnectionPool`](super::ConnectionPool) /
//! [`ConnectionFileSystem`](super::ConnectionFileSystem) (lazy connection, session reuse,
//! disconnect detection + reconnection, streaming listing, read/write, cancel) without depending on
//! a real network or a real protocol. [`MockConnectionProvider`] operates on the shared in-memory
//! tree [`MockRemote`], and a "session drop" can be injected at will with
//! [`MockRemote::kill_session`].

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// An in-memory entry (a directory or a file body).
#[derive(Clone)]
enum Entry {
    Dir,
    File(Vec<u8>),
}

/// The in-memory remote endpoint that tests share (shared through an Arc; `Clone` shares the
/// state).
#[derive(Clone)]
pub struct MockRemote {
    connects: Arc<AtomicUsize>,
    /// When set, `connect` fails with a connection refusal (`ConnectionRefused`) (#2139).
    refuse_connections: Arc<AtomicBool>,
    /// When set, each level of a path is snapped to the real spelling ignoring case (a stand-in for
    /// SFTP / FTP servers on Windows hosts, #2804).
    case_insensitive: Arc<AtomicBool>,
    tree: Arc<Mutex<BTreeMap<String, Entry>>>,
}

/// Converts a path into a normalized key (`/`-separated, trailing slash removed).
fn key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.len() > 1 {
        s.trim_end_matches('/').to_string()
    } else if s.is_empty() {
        "/".to_string()
    } else {
        s
    }
}

/// The parent key of a key (the root has no parent).
fn parent_key(k: &str) -> Option<String> {
    if k == "/" {
        return None;
    }
    match k.rfind('/') {
        Some(0) => Some("/".to_string()),
        Some(idx) => Some(k[..idx].to_string()),
        None => None,
    }
}

/// The key with `name` joined under a key (avoids a double slash directly under the root).
fn join_key(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The last segment of a key (the display name).
fn base_name(k: &str) -> String {
    k.rsplit('/').next().unwrap_or(k).to_string()
}

impl MockRemote {
    /// Creates a remote that has the specified directories.
    pub fn with_dirs(dirs: &[&str]) -> Self {
        let mut tree = BTreeMap::new();
        for d in dirs {
            tree.insert(key(Path::new(d)), Entry::Dir);
        }
        Self {
            connects: Arc::new(AtomicUsize::new(0)),
            refuse_connections: Arc::new(AtomicBool::new(false)),
            case_insensitive: Arc::new(AtomicBool::new(false)),
            tree: Arc::new(Mutex::new(tree)),
        }
    }

    /// Makes later `connect`s fail with a connection refusal (a stand-in for a server down or a
    /// momentary drop, #2139). Unlike `kill_session` it does not recover even on reconnection, so a
    /// "failure on the read side" can be made from outside the FS.
    pub fn refuse_connections(&self) {
        self.refuse_connections.store(true, Ordering::SeqCst);
    }

    /// Makes it a server that does not distinguish case (#2804). Later operations snap each level
    /// to the real spelling before looking it up (a level that does not exist stays as written).
    /// Listing returns the real spelling — as with a real server where `realpath` returns the
    /// spelling as input (OpenSSH + drvfs), listing is the only way to learn the real spelling.
    pub fn make_case_insensitive(&self) {
        self.case_insensitive.store(true, Ordering::SeqCst);
    }

    /// Converts `path` into a key of the tree. If case is not distinguished, each level is snapped
    /// to the real spelling.
    fn key_of(&self, path: &Path) -> String {
        self.fold(key(path))
    }

    /// Snaps each level of key `k` to the real spelling ignoring case (unchanged on a server that
    /// distinguishes case). The same spelling takes priority if there is one, otherwise a real item
    /// that differs only in case, and otherwise it stays as written.
    fn fold(&self, k: String) -> String {
        if !self.case_insensitive.load(Ordering::SeqCst) {
            return k;
        }
        let tree = self.tree.lock().unwrap();
        let mut resolved = "/".to_string();
        for seg in k.split('/').filter(|s| !s.is_empty()) {
            let exact = join_key(&resolved, seg);
            resolved = if tree.contains_key(&exact) {
                exact
            } else {
                tree.keys()
                    .find(|real| {
                        parent_key(real).as_deref() == Some(resolved.as_str())
                            && base_name(real).to_lowercase() == seg.to_lowercase()
                    })
                    .cloned()
                    .unwrap_or(exact)
            };
        }
        resolved
    }

    /// The counter of connection establishments (tests observe it with `.load()`).
    pub fn connect_count(&self) -> Arc<AtomicUsize> {
        self.connects.clone()
    }

    /// Puts in a file.
    pub fn put_file(&self, path: &str, bytes: &[u8]) {
        self.tree
            .lock()
            .unwrap()
            .insert(key(Path::new(path)), Entry::File(bytes.to_vec()));
    }

    /// Puts in a directory.
    pub fn put_dir(&self, path: &str) {
        self.tree
            .lock()
            .unwrap()
            .insert(key(Path::new(path)), Entry::Dir);
    }

    /// Reads a file body (`None` if it does not exist or is a directory).
    pub fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        let k = self.key_of(Path::new(path));
        match self.tree.lock().unwrap().get(&k) {
            Some(Entry::File(b)) => Some(b.clone()),
            _ => None,
        }
    }

    /// Puts a session into the "disconnected" state (operations on that session afterwards return a
    /// disconnect error).
    pub fn kill_session(&self, session: &MockSession) {
        session.alive.store(false, Ordering::SeqCst);
    }

    /// Makes a session "not reusable" (it does not disconnect, so operations go through; the pool
    /// closes it on return).
    pub fn spoil_session(&self, session: &MockSession) {
        session.reusable.store(false, Ordering::SeqCst);
    }
}

/// An established session. It is treated as disconnected once `alive` becomes false.
pub struct MockSession {
    alive: Arc<AtomicBool>,
    /// When false, `is_reusable` returns false (`spoil_session`).
    reusable: Arc<AtomicBool>,
}

/// The in-memory connection provider.
pub struct MockConnectionProvider {
    remote: MockRemote,
    /// Whether it declares exclusive creation (default false). When true, `create_file` also
    /// rejects an existing file.
    exclusive_create: bool,
    /// Whether it declares that the source is closed first in a transfer within the same instance
    /// (default false; #2796).
    needs_source_closed: bool,
    /// The injection point for the result of `canonicalize` (path string -> result; unregistered is
    /// `None`; #2805).
    canonical: Arc<Mutex<HashMap<String, Option<PathBuf>>>>,
}

impl MockConnectionProvider {
    pub fn new(remote: MockRemote) -> Self {
        Self {
            remote,
            exclusive_create: false,
            needs_source_closed: false,
            canonical: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Makes `canonicalize(path)` return `result` (#2805; unregistered is `None`).
    pub fn with_canonical(self, path: &str, result: Option<PathBuf>) -> Self {
        self.canonical
            .lock()
            .unwrap()
            .insert(path.to_string(), result);
        self
    }

    /// Makes it a provider that declares `needs_source_closed_before_write` (equivalent to WPD;
    /// #2796).
    pub fn with_needs_source_closed_before_write(mut self) -> Self {
        self.needs_source_closed = true;
        self
    }

    /// Makes it a provider that declares exclusive creation and also rejects an existing file in
    /// `create_file` (the declaration and the implementation are made to match).
    pub fn with_exclusive_create(mut self) -> Self {
        self.exclusive_create = true;
        self
    }

    /// Confirms that the session is alive (a disconnect error if it is dead).
    fn check_alive(session: &MockSession) -> Result<(), AppError> {
        if session.alive.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(AppError::Io(io::Error::new(
                ErrorKind::ConnectionReset,
                "mock session disconnected",
            )))
        }
    }

    fn item_for(&self, k: &str) -> Option<FileItem> {
        let tree = self.remote.tree.lock().unwrap();
        let (ft, size) = match tree.get(k)? {
            Entry::Dir => (FileType::Directory, 0u64),
            Entry::File(b) => (FileType::File, b.len() as u64),
        };
        Some(FileItem::new(
            base_name(k),
            PathBuf::from(k),
            ft,
            size,
            None,
            0,
        ))
    }
}

impl ConnectionProvider for MockConnectionProvider {
    type Session = MockSession;

    fn scheme(&self) -> &str {
        "mock"
    }

    fn default_port(&self) -> u16 {
        0
    }

    fn connect(
        &self,
        _profile: &ConnectionProfile,
        _credential: Option<&Credential>,
        _timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        if self.remote.refuse_connections.load(Ordering::SeqCst) {
            return Err(AppError::Io(io::Error::new(
                ErrorKind::ConnectionRefused,
                "mock connection refused",
            )));
        }
        self.remote.connects.fetch_add(1, Ordering::SeqCst);
        Ok(MockSession {
            alive: Arc::new(AtomicBool::new(true)),
            reusable: Arc::new(AtomicBool::new(true)),
        })
    }

    fn is_reusable(&self, session: &Self::Session) -> bool {
        session.reusable.load(Ordering::SeqCst)
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        Self::check_alive(session)?;
        let dk = self.remote.key_of(path);
        let tree = self.remote.tree.lock().unwrap();
        if dk != "/" && !matches!(tree.get(&dk), Some(Entry::Dir)) {
            return Err(AppError::PathNotFound(dk));
        }
        let mut items = Vec::new();
        for (k, entry) in tree.iter() {
            if parent_key(k).as_deref() == Some(dk.as_str()) {
                let (ft, size) = match entry {
                    Entry::Dir => (FileType::Directory, 0u64),
                    Entry::File(b) => (FileType::File, b.len() as u64),
                };
                items.push(FileItem::new(
                    base_name(k),
                    PathBuf::from(k),
                    ft,
                    size,
                    None,
                    0,
                ));
            }
        }
        Ok(items)
    }

    fn canonicalize(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        Self::check_alive(session)?;
        Ok(self
            .canonical
            .lock()
            .unwrap()
            .get(path.to_string_lossy().as_ref())
            .cloned()
            .flatten())
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        Self::check_alive(session)?;
        let k = self.remote.key_of(path);
        if k == "/" {
            return Ok(FileItem::new(
                "/".to_string(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        self.item_for(&k).ok_or(AppError::PathNotFound(k))
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        Self::check_alive(session)?;
        let k = self.remote.key_of(path);
        self.remote.tree.lock().unwrap().insert(k, Entry::Dir);
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base: &str,
    ) -> Result<PathBuf, AppError> {
        Self::check_alive(session)?;
        let k = self
            .remote
            .fold(join_key(&self.remote.key_of(parent), base));
        let mut tree = self.remote.tree.lock().unwrap();
        if self.exclusive_create && tree.contains_key(&k) {
            return Err(AppError::AlreadyExists(k));
        }
        tree.insert(k.clone(), Entry::File(Vec::new()));
        Ok(PathBuf::from(k))
    }

    fn supports_exclusive_create(&self) -> bool {
        self.exclusive_create
    }

    fn needs_source_closed_before_write(&self) -> bool {
        self.needs_source_closed
    }

    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError> {
        Self::check_alive(session)?;
        let tk = self.remote.key_of(target);
        let parent = parent_key(&tk).unwrap_or_else(|| "/".to_string());
        // Do not snap the new name. Even on a server that does not distinguish case, a rename to a
        // name that differs only in case changes the spelling (same as a rename on Windows). The
        // parent has already been snapped to the real spelling by `tk`.
        let nk = join_key(&parent, new_name);
        let mut tree = self.remote.tree.lock().unwrap();
        let entry = tree.remove(&tk).ok_or(AppError::PathNotFound(tk))?;
        tree.insert(nk, entry);
        Ok(())
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        Self::check_alive(session)?;
        let k = self.remote.key_of(path);
        let mut tree = self.remote.tree.lock().unwrap();
        // Delete the whole subtree (also removes what is under a directory).
        let prefix = format!("{k}/");
        tree.retain(|entry_key, _| entry_key != &k && !entry_key.starts_with(&prefix));
        Ok(())
    }

    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        Self::check_alive(session)?;
        let k = self.remote.key_of(path);
        let mut tree = self.remote.tree.lock().unwrap();
        if !matches!(tree.get(&k), Some(Entry::Dir)) {
            return Err(AppError::PathNotFound(k));
        }
        let prefix = format!("{k}/");
        if tree.keys().any(|entry_key| entry_key.starts_with(&prefix)) {
            return Err(AppError::Unknown(format!("not empty: {k}").into()));
        }
        tree.remove(&k);
        Ok(EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    fn copy_one(
        &self,
        session: &Self::Session,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Self::check_alive(session)?;
        let sk = self.remote.key_of(src);
        let name = new_name
            .map(str::to_string)
            .unwrap_or_else(|| base_name(&sk));
        let dk = self
            .remote
            .fold(join_key(&self.remote.key_of(dest_parent), &name));
        let mut tree = self.remote.tree.lock().unwrap();
        let bytes = match tree.get(&sk) {
            Some(Entry::File(b)) => b.clone(),
            _ => return Err(AppError::PathNotFound(sk)),
        };
        tree.insert(dk, Entry::File(bytes));
        Ok(())
    }

    fn move_one(
        &self,
        session: &Self::Session,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Self::check_alive(session)?;
        let sk = self.remote.key_of(src);
        let name = new_name
            .map(str::to_string)
            .unwrap_or_else(|| base_name(&sk));
        let dk = self
            .remote
            .fold(join_key(&self.remote.key_of(dest_parent), &name));
        let mut tree = self.remote.tree.lock().unwrap();
        let entry = tree.remove(&sk).ok_or(AppError::PathNotFound(sk))?;
        tree.insert(dk, entry);
        Ok(())
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        Self::check_alive(lease.get())?;
        let bytes = self
            .remote
            .read_file(&path.to_string_lossy().replace('\\', "/"))
            .ok_or(AppError::PathNotFound(self.remote.key_of(path)))?;
        Ok(Box::new(MockReader {
            _lease: lease,
            cursor: Cursor::new(bytes),
        }))
    }

    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
        _size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        Self::check_alive(lease.get())?;
        Ok(Box::new(MockWriter {
            lease,
            remote: self.remote.clone(),
            key: self.remote.key_of(path),
            buf: Vec::new(),
            committed: false,
            progress: progress_callback,
            cancel: cancellation_token,
        }))
    }

    fn supports_native_transfer(&self) -> bool {
        // It implements copy_one / move_one, so it opts into native transfer.
        true
    }
}

/// A reader that occupies one session through a lease (for verifying occupying streaming).
/// On drop `_lease` is dropped, and a healthy session returns to the pool.
struct MockReader {
    _lease: SessionLease<MockSession>,
    cursor: Cursor<Vec<u8>>,
}

impl Read for MockReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.cursor.read(buf)
    }
}

/// A writer that occupies one session through a lease. It commits to the remote on flush / drop.
/// On cancel (an I/O failure) it poisons the lease and does not return the session to the pool.
struct MockWriter {
    lease: SessionLease<MockSession>,
    remote: MockRemote,
    key: String,
    buf: Vec<u8>,
    committed: bool,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl MockWriter {
    fn commit(&mut self) {
        if self.committed {
            return;
        }
        self.remote
            .tree
            .lock()
            .unwrap()
            .insert(self.key.clone(), Entry::File(std::mem::take(&mut self.buf)));
        self.committed = true;
    }
}

impl Write for MockWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self
            .cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
        {
            // Treated as an I/O failure: do not return the broken (halfway) session to the pool.
            self.lease.poison();
            return Err(io::Error::new(ErrorKind::Interrupted, "cancelled"));
        }
        self.buf.extend_from_slice(data);
        if let Some(cb) = &self.progress {
            cb(self.buf.len() as u64);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.commit();
        Ok(())
    }
}

impl Drop for MockWriter {
    fn drop(&mut self) {
        // Commit also when dropped without being flushed.
        self.commit();
    }
}
