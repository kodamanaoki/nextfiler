//! SFTP プロバイダーの end-to-end 統合テスト（#539）。
//!
//! russh のサーバー側 + russh-sftp のサーバー側で**プロセス内 SFTP サーバー**を
//! ループバック上に立て、[`SftpProvider`] を実プロトコルで検証する。外部サーバーや
//! コンテナ無しで CI（windows-latest）でも走る。読み取り経路（ホスト鍵 TOFU →
//! パスワード認証 → 列挙 → stat → ダウンロード）に加え、Phase 3 の**書き込み**経路
//! （mkdir → create_file → open_write → 読み戻し → rename → 再帰削除、およびローカル→SFTP
//! クロスコピー）も同じサーバー上で通しで確認する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::{Credential, CredentialKind};
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use crate::infrastructure::sftp_filesystem::host_key::{HostKeyStatus, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use russh::keys::decode_secret_key;
use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File as SftpFile, FileAttributes, Handle as SftpHandle, Name, OpenFlags, Status,
    StatusCode, Version,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Mutex;

/// テストサーバーの host 鍵（使い捨て ed25519）。rand のバージョン差を避けるため、
/// 実行時生成ではなく固定 PEM を読み込む。
const TEST_HOST_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACAt72yWy9LB8PiKNzoop+O8WQC7sdN7r4V9mDcUMY+LDAAAAJg7z1SNO89U
jQAAAAtzc2gtZWQyNTUxOQAAACAt72yWy9LB8PiKNzoop+O8WQC7sdN7r4V9mDcUMY+LDA
AAAEChCdnhwVWifQlVou1r9h2tSdgE9jvz3F5MXjZrmPtvHy3vbJbL0sHw+Io3Oiin47xZ
ALux03uvhX2YNxQxj4sMAAAAE25leHRmaWxlci1zZnRwLXRlc3QBAg==
-----END OPENSSH PRIVATE KEY-----
";

// ─── プロセス内 SFTP サーバー ──────────────────────────────────────────────

/// インメモリのサーバー FS。パスをキーにディレクトリ／ファイルを持つ。
#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
}

type Tree = BTreeMap<String, Node>;

/// 書き込みを検証できるよう `Arc<Mutex<Tree>>` で共有する（読み取りテストは書き換えないが、
/// 同じ機構を共有するため型は揃える）。
type SharedTree = Arc<Mutex<Tree>>;

fn sample_tree() -> SharedTree {
    let mut t = Tree::new();
    t.insert("/".to_string(), Node::Dir);
    t.insert(
        "/hello.txt".to_string(),
        Node::File(b"Hello, SFTP!\n".to_vec()),
    );
    t.insert("/sub".to_string(), Node::Dir);
    t.insert(
        "/sub/nested.bin".to_string(),
        Node::File((0u8..200).collect()),
    );
    Arc::new(Mutex::new(t))
}

/// 書き込みテスト用の初期ツリー（root と書き込み先ディレクトリのみ）。
fn writable_tree() -> SharedTree {
    let mut t = Tree::new();
    t.insert("/".to_string(), Node::Dir);
    t.insert("/upload".to_string(), Node::Dir);
    Arc::new(Mutex::new(t))
}

/// `path` の直下の子（フルパス）を返す。
fn children_of(tree: &Tree, dir: &str) -> Vec<String> {
    let prefix = if dir == "/" {
        "/".to_string()
    } else {
        format!("{dir}/")
    };
    tree.keys()
        .filter(|k| {
            k.starts_with(&prefix)
                && *k != dir
                && k[prefix.len()..]
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .count()
                    == 1
        })
        .cloned()
        .collect()
}

fn base_name(path: &str) -> String {
    let t = path.trim_end_matches('/');
    t.rsplit('/').next().unwrap_or(t).to_string()
}

fn dir_attrs() -> FileAttributes {
    FileAttributes {
        permissions: Some(0o040755),
        ..Default::default()
    }
}

fn file_attrs(len: u64) -> FileAttributes {
    FileAttributes {
        size: Some(len),
        permissions: Some(0o100644),
        ..Default::default()
    }
}

fn attrs_for(node: &Node) -> FileAttributes {
    match node {
        Node::Dir => dir_attrs(),
        Node::File(b) => file_attrs(b.len() as u64),
    }
}

#[derive(Clone)]
struct TestServer {
    tree: SharedTree,
}

impl russh::server::Server for TestServer {
    type Handler = SshHandler;
    fn new_client(&mut self, _addr: Option<SocketAddr>) -> SshHandler {
        SshHandler {
            tree: self.tree.clone(),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct SshHandler {
    tree: SharedTree,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

/// テストサーバーが受理する唯一のパスワード。誤資格情報は拒否し、認証事前検証
/// （[`SftpProvider::validate_connection`]）の accept/reject 双方をテストできるようにする。
const SERVER_PASSWORD: &str = "hunter2";

impl russh::server::Handler for SshHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        if password == SERVER_PASSWORD {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            let channel = self.channels.lock().await.remove(&channel_id).unwrap();
            session.channel_success(channel_id)?;
            let handler = SftpHandler {
                tree: self.tree.clone(),
                dir_read: HashSet::new(),
            };
            russh_sftp::server::run(channel.into_stream(), handler).await;
        } else {
            session.channel_failure(channel_id)?;
        }
        Ok(())
    }
}

/// インメモリツリーを SFTP プロトコルで公開する読み書きハンドラー。
struct SftpHandler {
    tree: SharedTree,
    /// 既に一覧を返した opendir ハンドル（次回 readdir で Eof を返す）。
    dir_read: HashSet<String>,
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

impl russh_sftp::server::Handler for SftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        // "." → "/"。それ以外はそのまま返す。
        let resolved = if path == "." { "/".to_string() } else { path };
        Ok(Name {
            id,
            files: vec![SftpFile::dummy(resolved)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let tree = self.tree.lock().await;
        let node = tree.get(&path).ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: attrs_for(node),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<SftpHandle, Self::Error> {
        let tree = self.tree.lock().await;
        match tree.get(&path) {
            Some(Node::Dir) => {
                drop(tree);
                self.dir_read.remove(&path);
                Ok(SftpHandle { id, handle: path })
            }
            _ => Err(StatusCode::NoSuchFile),
        }
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        if self.dir_read.contains(&handle) {
            return Err(StatusCode::Eof);
        }
        self.dir_read.insert(handle.clone());
        let tree = self.tree.lock().await;
        let files = children_of(&tree, &handle)
            .into_iter()
            .map(|child| {
                let node = tree.get(&child).unwrap();
                SftpFile::new(base_name(&child), attrs_for(node))
            })
            .collect();
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<SftpHandle, Self::Error> {
        let mut tree = self.tree.lock().await;
        if pflags.contains(OpenFlags::WRITE) {
            // 書き込みオープン。CREATE|TRUNCATE の `create` 相当。既存ディレクトリは不可。
            match tree.get(&filename) {
                Some(Node::Dir) => return Err(StatusCode::Failure),
                _ => {
                    if pflags.contains(OpenFlags::TRUNCATE) || !tree.contains_key(&filename) {
                        tree.insert(filename.clone(), Node::File(Vec::new()));
                    }
                }
            }
            Ok(SftpHandle {
                id,
                handle: filename,
            })
        } else {
            // 読み取りオープン。既存ファイルのみ。
            match tree.get(&filename) {
                Some(Node::File(_)) => Ok(SftpHandle {
                    id,
                    handle: filename,
                }),
                Some(Node::Dir) => Err(StatusCode::Failure),
                None => Err(StatusCode::NoSuchFile),
            }
        }
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let tree = self.tree.lock().await;
        let Some(Node::File(bytes)) = tree.get(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        let start = offset as usize;
        if start >= bytes.len() {
            return Err(StatusCode::Eof);
        }
        let end = (start + len as usize).min(bytes.len());
        Ok(Data {
            id,
            data: bytes[start..end].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let mut tree = self.tree.lock().await;
        let Some(Node::File(bytes)) = tree.get_mut(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        let start = offset as usize;
        let end = start + data.len();
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(&data);
        Ok(ok_status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let mut tree = self.tree.lock().await;
        if tree.contains_key(&path) {
            return Err(StatusCode::Failure);
        }
        tree.insert(path, Node::Dir);
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let mut tree = self.tree.lock().await;
        match tree.get(&path) {
            Some(Node::Dir) => {}
            Some(Node::File(_)) => return Err(StatusCode::Failure),
            None => return Err(StatusCode::NoSuchFile),
        }
        // 空ディレクトリのみ削除できる（OpenSSH と同じ）。
        if !children_of(&tree, &path).is_empty() {
            return Err(StatusCode::Failure);
        }
        tree.remove(&path);
        Ok(ok_status(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let mut tree = self.tree.lock().await;
        match tree.get(&filename) {
            Some(Node::File(_)) => {
                tree.remove(&filename);
                Ok(ok_status(id))
            }
            Some(Node::Dir) => Err(StatusCode::Failure),
            None => Err(StatusCode::NoSuchFile),
        }
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let mut tree = self.tree.lock().await;
        let Some(node) = tree.remove(&oldpath) else {
            return Err(StatusCode::NoSuchFile);
        };
        tree.insert(newpath, node);
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, _handle: String) -> Result<Status, Self::Error> {
        Ok(ok_status(id))
    }
}

/// ループバック上にテストサーバーを立て、`(port, ランタイム保持ガード)` を返す。
/// ランタイムはテスト終了まで生かす（drop で受理ループが止まる）。
fn start_server(tree: SharedTree) -> (u16, Runtime) {
    let rt = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt.block_on(async { TcpListener::bind("127.0.0.1:0").await.unwrap() });
    let port = listener.local_addr().unwrap().port();
    let key = decode_secret_key(TEST_HOST_KEY_PEM, None).unwrap();
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let mut server = TestServer { tree };
    rt.spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    (port, rt)
}

/// クライアント側（プロバイダー）のランタイム。
fn client_runtime() -> Arc<Runtime> {
    Arc::new(
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    )
}

fn profile(port: u16) -> ConnectionProfile {
    ConnectionProfile {
        scheme: "sftp".to_string(),
        host: "127.0.0.1".to_string(),
        port: Some(port),
        path: None,
        username: Some("alice".to_string()),
        domain: None,
        display_name: None,
        credential_kind: Some(CredentialKind::UsernamePassword),
    }
}

fn password_credential() -> Credential {
    Credential::UsernamePassword {
        username: "alice".to_string(),
        domain: None,
        password: SERVER_PASSWORD.to_string(),
    }
}

/// ホスト鍵 TOFU → 列挙 → stat → ダウンロードを実プロトコルで通す。
#[test]
fn test_end_to_end_read_over_real_sftp() {
    let (port, _server_rt) = start_server(sample_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    // TOFU: 初回はホスト鍵が未知。プローブで取得して信頼登録する。
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .expect("host key probe should succeed");
    assert_eq!(captured.status, HostKeyStatus::New);
    assert!(captured.fingerprint.starts_with("SHA256:"));
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();

    // 信頼済みホストへ接続する FS を構築（プロバイダーは同じ known_hosts を共有）。
    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    // ルート列挙。
    let root = collect_directory(&fs, Path::new("/")).unwrap();
    let mut names: Vec<_> = root.iter().map(|i| i.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["hello.txt", "sub"]);
    // ディレクトリ／ファイルの別が取れている。
    let sub = root.iter().find(|i| i.name == "sub").unwrap();
    assert!(sub.is_dir());
    let hello = root.iter().find(|i| i.name == "hello.txt").unwrap();
    assert!(!hello.is_dir());
    assert_eq!(hello.size, 13);

    // stat。
    let item = fs.get_item(Path::new("/hello.txt")).unwrap();
    assert_eq!(item.name, "hello.txt");
    assert_eq!(item.size, 13);

    // サブディレクトリ列挙。
    let sub_items = collect_directory(&fs, Path::new("/sub")).unwrap();
    assert_eq!(sub_items.len(), 1);
    assert_eq!(sub_items[0].name, "nested.bin");
    assert_eq!(sub_items[0].size, 200);

    // ダウンロード（open_read → 全読み）。
    let mut reader = fs.open_read(Path::new("/hello.txt")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf, b"Hello, SFTP!\n");

    // 大きめファイル（複数チャンクになり得る）も正しく読める。
    let mut reader = fs.open_read(Path::new("/sub/nested.bin")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf, (0u8..200).collect::<Vec<u8>>());
}

/// 記録済みと異なるホスト鍵は Strict 接続で拒否される（改竄検出）。
#[test]
fn test_connect_rejects_mismatched_host_key() {
    let (port, _server_rt) = start_server(sample_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    // わざと誤ったフィンガープリントを登録しておく。
    known_hosts
        .insert("127.0.0.1", port, "SHA256:bogusbogusbogus")
        .unwrap();
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    // 接続時にホスト鍵不一致で失敗する（列挙が Err）。
    let result = collect_directory(&fs, Path::new("/"));
    assert!(
        result.is_err(),
        "mismatched host key must be rejected, got {result:?}"
    );
}

/// 書き込み経路を実プロトコルで通す: mkdir → create_file → open_write → 読み戻し →
/// rename → 再帰削除。
#[test]
fn test_end_to_end_write_over_real_sftp() {
    let (port, _server_rt) = start_server(writable_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();
    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    // create_dir: 新しいディレクトリを作る。
    fs.create_dir(Path::new("/upload/newdir"), None).unwrap();
    assert!(fs.exists(Path::new("/upload/newdir")));

    // create_file: 空ファイルを作る。
    let created = fs
        .create_file(Path::new("/upload/newdir"), "empty.txt")
        .unwrap();
    assert_eq!(
        created,
        std::path::PathBuf::from("/upload/newdir/empty.txt")
    );
    let stat = fs.get_item(Path::new("/upload/newdir/empty.txt")).unwrap();
    assert_eq!(stat.size, 0);

    // open_write: バイト列をアップロードし、読み戻して一致を確認する。
    let payload: Vec<u8> = (0u8..250).cycle().take(5000).collect();
    {
        use std::io::Write;
        let mut writer = fs
            .open_write(
                Path::new("/upload/data.bin"),
                Some(payload.len() as u64),
                None,
                None,
            )
            .unwrap();
        writer.write_all(&payload).unwrap();
        writer.flush().unwrap();
    }
    let uploaded = fs.get_item(Path::new("/upload/data.bin")).unwrap();
    assert_eq!(uploaded.size, payload.len() as u64);
    let mut reader = fs.open_read(Path::new("/upload/data.bin")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf, payload, "uploaded bytes must round-trip");

    // rename: 同一ディレクトリ内で改名する。
    fs.rename(Path::new("/upload/data.bin"), "renamed.bin", None)
        .unwrap();
    assert!(!fs.exists(Path::new("/upload/data.bin")));
    assert!(fs.exists(Path::new("/upload/renamed.bin")));

    // 再帰削除: 配下にファイルを持つディレクトリを消す。
    fs.delete_items(
        &[std::path::PathBuf::from("/upload/newdir")],
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(!fs.exists(Path::new("/upload/newdir")));
    assert!(!fs.exists(Path::new("/upload/newdir/empty.txt")));

    // 単一ファイル削除。
    fs.delete_items(
        &[std::path::PathBuf::from("/upload/renamed.bin")],
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(!fs.exists(Path::new("/upload/renamed.bin")));
}

/// キャンセルトークンが立っている open_write は最初の write で中断される。
#[test]
fn test_open_write_honors_cancellation() {
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    let (port, _server_rt) = start_server(writable_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .unwrap();
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();
    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    let cancel = Arc::new(AtomicBool::new(true));
    let mut writer = fs
        .open_write(Path::new("/upload/cancelled.bin"), None, None, Some(cancel))
        .unwrap();
    // 中断は `ErrorKind::Other`（再試行されない種別）で返る。`write_all` は `Interrupted` を
    // 再試行してしまうため、そこには該当させない。
    let err = writer.write_all(b"never committed").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
}

/// ローカル → SFTP のクロス FS コピーを実プロトコルで通す。ジョブ層の
/// [`cross_fs_copy_items`](crate::application::job_manager::cross_fs_copy_items) が、実
/// [`LocalFileSystem`](crate::infrastructure::local_filesystem::LocalFileSystem) の `open_read` と
/// SFTP の `open_write` を橋渡しして 1 ファイルをアップロードすることを確認する（同一サーバー
/// コピーではなく、別 FS 間ストリーミング経路の検証）。
#[test]
fn test_cross_fs_copy_local_to_sftp() {
    use crate::application::job_manager::cross_fs_copy_items;
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use std::io::Write as _;

    // 宛先: in-process SFTP サーバー。
    let (port, _server_rt) = start_server(writable_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .unwrap();
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();
    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(ConnectionFileSystem::new(pool));

    // 出所: 実ローカル FS 上の一時ファイル。
    let src_dir = tempfile::tempdir().unwrap();
    let src_path = src_dir.path().join("local.txt");
    let payload: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    std::fs::File::create(&src_path)
        .unwrap()
        .write_all(&payload)
        .unwrap();
    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

    let delegate = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, result) = cross_fs_copy_items(
        vec![src_path.clone()],
        src_fs,
        PathBuf::from("/upload"),
        dest_fs.clone(),
        &progress,
        None,
        &mut conflict,
    );
    result.expect("cross-fs copy local -> sftp should succeed");
    assert_eq!(outcomes.len(), 1);

    // SFTP 側に同名でアップロードされ、バイトが一致する。
    let uploaded = dest_fs.get_item(Path::new("/upload/local.txt")).unwrap();
    assert_eq!(uploaded.size, payload.len() as u64);
    let mut reader = dest_fs.open_read(Path::new("/upload/local.txt")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(
        buf, payload,
        "cross-fs uploaded bytes must match the local source"
    );
}

/// 認証事前検証（[`SftpProvider::validate_connection`]）が、正しい資格情報では `Ok`、誤った
/// パスワードでは `Err(AuthenticationError)` を返すことを実プロトコルで確認する。接続ダイアログの
/// フローはこの結果で誤資格情報の保存・キャッシュを回避する。
#[test]
fn test_validate_connection_accepts_correct_rejects_wrong() {
    use crate::domain::error::AppError;

    let (port, _server_rt) = start_server(writable_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    // ホスト鍵は Strict 検証されるため、事前にプローブして信頼登録する。
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .unwrap();
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();

    // 正しいパスワード → 認証成功で Ok。
    provider
        .validate_connection(
            &profile(port),
            &password_credential(),
            Duration::from_secs(10),
        )
        .expect("correct credential must validate");

    // 誤ったパスワード → サーバーが拒否し AuthenticationError。
    let wrong = Credential::UsernamePassword {
        username: "alice".to_string(),
        domain: None,
        password: "wrong-password".to_string(),
    };
    let err = provider
        .validate_connection(&profile(port), &wrong, Duration::from_secs(10))
        .expect_err("wrong credential must be rejected");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "expected AuthenticationError, got {err:?}"
    );
}
