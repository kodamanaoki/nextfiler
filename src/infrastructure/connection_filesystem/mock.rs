//! テスト用のインメモリ接続 provider（#890）。
//!
//! 実ネットワーク・実プロトコルに依存せず、[`ConnectionPool`](super::ConnectionPool) /
//! [`ConnectionFileSystem`](super::ConnectionFileSystem) の機構
//! （遅延接続・セッション再利用・切断検出＋再接続・ストリーミング列挙・read/write・cancel）を
//! 検証するための最小実装。共有インメモリツリー [`MockRemote`] を [`MockConnectionProvider`] が
//! 操作し、[`MockRemote::kill_session`] で「セッション断」を任意に注入できる。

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

/// インメモリのエントリ（ディレクトリ or ファイル本体）。
#[derive(Clone)]
enum Entry {
    Dir,
    File(Vec<u8>),
}

/// テストが共有するインメモリ・リモートエンドポイント（Arc 共有・`Clone` で状態を共有）。
#[derive(Clone)]
pub struct MockRemote {
    connects: Arc<AtomicUsize>,
    /// 立っていると `connect` が接続拒否（`ConnectionRefused`）で失敗する（#2139）。
    refuse_connections: Arc<AtomicBool>,
    /// 立っていると、パスの各段を大小を無視して実在の綴りへ寄せる（Windows ホストの SFTP /
    /// FTP サーバーの代役、#2804）。
    case_insensitive: Arc<AtomicBool>,
    tree: Arc<Mutex<BTreeMap<String, Entry>>>,
}

/// パスを正規化キー（`/` 区切り・末尾スラッシュ除去）へ変換する。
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

/// キーの親キー（ルートは親なし）。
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

/// キー配下に `name` を連結したキー（ルート直下の二重スラッシュを避ける）。
fn join_key(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// キーの末尾セグメント（表示名）。
fn base_name(k: &str) -> String {
    k.rsplit('/').next().unwrap_or(k).to_string()
}

impl MockRemote {
    /// 指定ディレクトリ群を持つリモートを作る。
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

    /// 以後の `connect` を接続拒否で失敗させる（サーバー停止・瞬断の代役、#2139）。
    /// `kill_session` と違い再接続でも回復しないので、「読み口の失敗」を FS の外から作れる。
    pub fn refuse_connections(&self) {
        self.refuse_connections.store(true, Ordering::SeqCst);
    }

    /// 大小を区別しないサーバーにする（#2804）。以後の操作は、各段を実在の綴りへ寄せてから
    /// 引く（無い段は書かれたまま）。列挙は実在の綴りを返す——`realpath` が入力どおりの綴りを
    /// 返す実サーバー（OpenSSH + drvfs）と同じく、実表記を知る手段は列挙だけ。
    pub fn make_case_insensitive(&self) {
        self.case_insensitive.store(true, Ordering::SeqCst);
    }

    /// `path` を木のキーへ変換する。大小を区別しないなら各段を実在の綴りへ寄せる。
    fn key_of(&self, path: &Path) -> String {
        self.fold(key(path))
    }

    /// キー `k` の各段を、大小を無視して実在の綴りへ寄せる（区別するサーバーではそのまま）。
    /// 同じ綴りがあればそれを優先し、無ければ大小だけ違う実在の項目、それも無ければ書かれたまま。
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

    /// 接続確立回数のカウンタ（テストが `.load()` で観測する）。
    pub fn connect_count(&self) -> Arc<AtomicUsize> {
        self.connects.clone()
    }

    /// ファイルを投入する。
    pub fn put_file(&self, path: &str, bytes: &[u8]) {
        self.tree
            .lock()
            .unwrap()
            .insert(key(Path::new(path)), Entry::File(bytes.to_vec()));
    }

    /// ディレクトリを投入する。
    pub fn put_dir(&self, path: &str) {
        self.tree
            .lock()
            .unwrap()
            .insert(key(Path::new(path)), Entry::Dir);
    }

    /// ファイル本体を読む（存在しない／ディレクトリなら `None`）。
    pub fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        let k = self.key_of(Path::new(path));
        match self.tree.lock().unwrap().get(&k) {
            Some(Entry::File(b)) => Some(b.clone()),
            _ => None,
        }
    }

    /// セッションを「切断」状態にする（以後そのセッション上の操作は切断エラーを返す）。
    pub fn kill_session(&self, session: &MockSession) {
        session.alive.store(false, Ordering::SeqCst);
    }

    /// セッションを「再利用不可」にする（切断はしないので操作は通る。プールは返却時に閉じる）。
    pub fn spoil_session(&self, session: &MockSession) {
        session.reusable.store(false, Ordering::SeqCst);
    }
}

/// 確立済みセッション。`alive` が false になると切断扱い。
pub struct MockSession {
    alive: Arc<AtomicBool>,
    /// false のとき `is_reusable` が false を返す（`spoil_session`）。
    reusable: Arc<AtomicBool>,
}

/// インメモリ接続 provider。
pub struct MockConnectionProvider {
    remote: MockRemote,
    /// 排他的作成を宣言するか（既定 false）。true のとき `create_file` も既存を拒否する。
    exclusive_create: bool,
    /// 同一インスタンス内の転送で出所を先に閉じることを宣言するか（既定 false。#2796）。
    needs_source_closed: bool,
    /// `canonicalize` の結果の差し込み口（パス文字列 -> 結果。未登録は `None`。#2805）。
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

    /// `canonicalize(path)` が `result` を返すようにする（#2805。未登録は `None`）。
    pub fn with_canonical(self, path: &str, result: Option<PathBuf>) -> Self {
        self.canonical
            .lock()
            .unwrap()
            .insert(path.to_string(), result);
        self
    }

    /// `needs_source_closed_before_write` を宣言する provider にする（WPD 相当。#2796）。
    pub fn with_needs_source_closed_before_write(mut self) -> Self {
        self.needs_source_closed = true;
        self
    }

    /// 排他的作成を宣言し、`create_file` も既存を拒否する provider にする（宣言と実装を一致させる）。
    pub fn with_exclusive_create(mut self) -> Self {
        self.exclusive_create = true;
        self
    }

    /// セッションが生きていることを確認する（死んでいれば切断エラー）。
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
        // 新しい名前は寄せない。大小を区別しないサーバーでも、大小だけ違う名前への改名は綴りを
        // 変える（Windows の改名と同じ）。親は `tk` が既に実在の綴りへ寄せてある。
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
        // サブツリーごと削除する（ディレクトリ配下も消す）。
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
        // copy_one / move_one を実装しているため native 転送を opt-in する。
        true
    }
}

/// リースで 1 本のセッションを占有するリーダー（占有ストリーミングの検証用）。
/// drop で `_lease` が drop され、健全なセッションはプールへ返る。
struct MockReader {
    _lease: SessionLease<MockSession>,
    cursor: Cursor<Vec<u8>>,
}

impl Read for MockReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.cursor.read(buf)
    }
}

/// リースで 1 本のセッションを占有するライター。flush / drop でリモートへコミットする。
/// cancel（I/O 失敗）時はリースを poison してセッションをプールへ返さない。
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
            // I/O 失敗扱い: 壊れた（中途）セッションをプールへ返さない。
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
        // flush されずに drop された場合もコミットする。
        self.commit();
    }
}
