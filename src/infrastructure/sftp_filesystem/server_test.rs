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
use crate::domain::error::AppError;
use crate::domain::file_system::{
    EmptyDirRemoval, FileSystem, TimestampSupport, WritableFileSystem, collect_directory,
};
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use crate::infrastructure::sftp_filesystem::agent::DynAgentClient;
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{HostKeyStatus, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use crate::infrastructure::sftp_filesystem::session::{self, ClientHandler};
use russh::client::Handle;
use russh::keys::{PublicKey, decode_secret_key};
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
use std::sync::atomic::{AtomicUsize, Ordering};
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
    /// シンボリックリンク（`lstat` が `LNK` を返す。中身は辿らないので保持しない）。#1828
    Symlink,
    /// `lstat` の応答をテストが直接決める項目（#1828）。属性は任意フィールドなので、
    /// **欠けた応答**（`permissions` を返さない等）を模すのに使う——ノード種別から組み立てる
    /// [`attrs_for`] では表せない。
    Raw(FileAttributes),
}

type Tree = BTreeMap<String, Node>;

/// 書き込みを検証できるよう `Arc<Mutex<Tree>>` で共有する（読み取りテストは書き換えないが、
/// 同じ機構を共有するため型は揃える）。
type SharedTree = Arc<Mutex<Tree>>;

/// `SSH_FXP_SETSTAT` で**サーバーが受け取ったそのままの属性**をパスごとに持つ（#1828）。
///
/// 値を `FileAttributes` のまま保つのが肝で、「送られなかった項目は `None` のまま」を
/// テストから見える形にする——`size` や `permissions` が入っていれば、更新日時を直すだけの
/// はずの操作がファイルを切り詰め／モードを書き換えていることになる。
/// [`SftpHandler::stat`] はここに入った `atime` / `mtime` を返すので、書いた値の読み戻しも
/// 同じ 1 つの状態で確かめられる。
type SharedAttrs = Arc<Mutex<HashMap<String, FileAttributes>>>;

/// 更新日時テストの種となるアクセス日時（2001-09-09T01:46:40Z）。
///
/// `SETSTAT` の `ACMODTIME` はアクセス日時と更新日時を**対で**送るフラグなので、更新日時だけを
/// 変えたいときも現在のアクセス日時を読んで詰め直す必要がある。0 以外の値を種にしておくと、
/// 詰め直しを忘れた実装（russh-sftp は `None` を 0 として書き出す）が赤で落ちる。
const SEED_ATIME: u32 = 1_000_000_000;

/// 更新日時テストの種となる更新日時（2005-03-18T01:58:31Z）。
const SEED_MTIME: u32 = 1_111_111_111;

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

fn link_attrs() -> FileAttributes {
    FileAttributes {
        permissions: Some(0o120777),
        ..Default::default()
    }
}

fn attrs_for(node: &Node) -> FileAttributes {
    match node {
        Node::Dir => dir_attrs(),
        Node::File(b) => file_attrs(b.len() as u64),
        Node::Symlink => link_attrs(),
        Node::Raw(attrs) => attrs.clone(),
    }
}

#[derive(Clone)]
struct TestServer {
    tree: SharedTree,
    /// `setstat` が受け取った属性（#1828）。
    attrs: SharedAttrs,
    /// 公開鍵認証で受理する唯一の鍵（`None` なら公開鍵認証を一切受理しない）。
    /// SSH エージェント認証（#949）のテストで使う。
    authorized_key: Option<PublicKey>,
    /// 署名検証まで到達した公開鍵認証の試行回数（#949。「鍵を順に試す」の観測点）。
    publickey_attempts: Arc<AtomicUsize>,
    /// `realpath` が解決する別名の表（リンク接頭辞 → 実接頭辞。#2805）。空なら解決しない。
    aliases: Arc<Vec<(String, String)>>,
}

impl russh::server::Server for TestServer {
    type Handler = SshHandler;
    fn new_client(&mut self, _addr: Option<SocketAddr>) -> SshHandler {
        SshHandler {
            tree: self.tree.clone(),
            attrs: self.attrs.clone(),
            authorized_key: self.authorized_key.clone(),
            publickey_attempts: self.publickey_attempts.clone(),
            aliases: self.aliases.clone(),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct SshHandler {
    tree: SharedTree,
    attrs: SharedAttrs,
    authorized_key: Option<PublicKey>,
    publickey_attempts: Arc<AtomicUsize>,
    aliases: Arc<Vec<(String, String)>>,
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

    /// 公開鍵認証。`authorized_key` と鍵素材が一致する鍵だけを受理する（署名検証は russh が
    /// このメソッドの手前で済ませているため、ここは「その鍵を許可するか」だけを判断する）。
    ///
    /// `PublicKey` 同士の `==` はコメントも比較する。エージェント／プロトコル経由で届く鍵は
    /// コメントを持たないため、`authorized_keys` と同じく **`key_data` で照合**する。
    async fn auth_publickey(
        &mut self,
        _user: &str,
        public_key: &PublicKey,
    ) -> Result<Auth, Self::Error> {
        self.publickey_attempts.fetch_add(1, Ordering::SeqCst);
        if self.authorized_key.as_ref().map(|k| k.key_data()) == Some(public_key.key_data()) {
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
                attrs: self.attrs.clone(),
                dir_read: HashSet::new(),
                aliases: self.aliases.clone(),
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
    /// `setstat` で受け取った属性（`stat` の応答にも反映する）。
    attrs: SharedAttrs,
    /// 既に一覧を返した opendir ハンドル（次回 readdir で Eof を返す）。
    dir_read: HashSet<String>,
    /// `realpath` が解決する別名の表（リンク接頭辞 → 実接頭辞。#2805）。
    aliases: Arc<Vec<(String, String)>>,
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
        // "." → "/"。別名表に一致する接頭辞（成分境界で）は実接頭辞へ置き換える（#2805。
        // 実 OpenSSH の realpath はリンクを解決して返す）。それ以外はそのまま返す。
        let resolved = if path == "." {
            "/".to_string()
        } else {
            self.aliases
                .iter()
                .find_map(|(link, real)| {
                    if path == *link {
                        Some(real.clone())
                    } else {
                        path.strip_prefix(&format!("{link}/"))
                            .map(|rest| format!("{real}/{rest}"))
                    }
                })
                .unwrap_or(path)
        };
        Ok(Name {
            id,
            files: vec![SftpFile::dummy(resolved)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let tree = self.tree.lock().await;
        let node = tree.get(&path).ok_or(StatusCode::NoSuchFile)?;
        let mut attrs = attrs_for(node);
        // 種 / `setstat` で入った日時があればそれを返す（書いた値の読み戻し）。
        if let Some(stored) = self.attrs.lock().await.get(&path) {
            attrs.atime = stored.atime;
            attrs.mtime = stored.mtime;
        }
        Ok(Attrs { id, attrs })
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
                Some(Node::Dir) | Some(Node::Symlink) | Some(Node::Raw(_)) => {
                    Err(StatusCode::Failure)
                }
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
            Some(Node::File(_)) | Some(Node::Symlink) | Some(Node::Raw(_)) => {
                return Err(StatusCode::Failure);
            }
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
            Some(Node::File(_)) | Some(Node::Symlink) | Some(Node::Raw(_)) => {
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

    /// `SSH_FXP_SETSTAT`（#1828）。受け取った属性を**そのまま**控える。
    ///
    /// 実サーバーは立っているフラグの項目だけを適用するが、ここでは「何が送られてきたか」を
    /// テストへ見せるのが目的なので、加工せずに保存する。
    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        if !self.tree.lock().await.contains_key(&path) {
            return Err(StatusCode::NoSuchFile);
        }
        self.attrs.lock().await.insert(path, attrs);
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, _handle: String) -> Result<Status, Self::Error> {
        Ok(ok_status(id))
    }
}

/// ループバック上にテストサーバーを立て、`(port, ランタイム保持ガード)` を返す。
/// ランタイムはテスト終了まで生かす（drop で受理ループが止まる）。
fn start_server(tree: SharedTree) -> (u16, Runtime) {
    let (port, rt, _attrs, _attempts) = start_server_with_authorized_key(tree, None);
    (port, rt)
}

/// [`start_server`] の属性つき版。第 3 要素で `setstat` が受け取った属性を覗ける（#1828）。
fn start_server_with_attrs(tree: SharedTree) -> (u16, Runtime, SharedAttrs) {
    let (port, rt, attrs, _attempts) = start_server_with_authorized_key(tree, None);
    (port, rt, attrs)
}

/// [`start_server`] の公開鍵認証つき版。`authorized_key` を渡すと、その鍵だけを
/// `publickey` 認証で受理する。第 3 要素は署名検証まで到達した公開鍵認証の試行回数。
fn start_server_with_authorized_key(
    tree: SharedTree,
    authorized_key: Option<PublicKey>,
) -> (u16, Runtime, SharedAttrs, Arc<AtomicUsize>) {
    start_server_full(tree, authorized_key, &[])
}

/// [`start_server`] の別名つき版。`aliases` は `(リンク接頭辞, 実接頭辞)` で、`realpath` だけが
/// 解決する（#2805。他のハンドラーは変えないので、別名側にも同じ中身の Node を置いて見せる）。
fn start_server_with_aliases(tree: SharedTree, aliases: &[(&str, &str)]) -> (u16, Runtime) {
    let (port, rt, _attrs, _attempts) = start_server_full(tree, None, aliases);
    (port, rt)
}

fn start_server_full(
    tree: SharedTree,
    authorized_key: Option<PublicKey>,
    aliases: &[(&str, &str)],
) -> (u16, Runtime, SharedAttrs, Arc<AtomicUsize>) {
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
        // 既定は 1 秒。認証失敗を確かめるテストがその分だけ待たされるため短くする。
        auth_rejection_time: Duration::from_millis(10),
        ..Default::default()
    });
    let publickey_attempts = Arc::new(AtomicUsize::new(0));
    let attrs: SharedAttrs = Arc::new(Mutex::new(HashMap::new()));
    let mut server = TestServer {
        tree,
        attrs: attrs.clone(),
        authorized_key,
        publickey_attempts: publickey_attempts.clone(),
        aliases: Arc::new(
            aliases
                .iter()
                .map(|(l, r)| (l.to_string(), r.to_string()))
                .collect(),
        ),
    };
    rt.spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    (port, rt, attrs, publickey_attempts)
}

/// クライアント側（プロバイダー）のランタイム。
fn client_runtime() -> Arc<SftpRuntime> {
    Arc::new(SftpRuntime::new(
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    ))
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
    fs.create_dir(Path::new("/upload"), "newdir", None).unwrap();
    assert!(fs.exists(Path::new("/upload/newdir")));

    // create_file: 空ファイルを作る。
    let created = fs
        .create_file(Path::new("/upload/newdir"), "empty.txt", None)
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

/// `remove_empty_dir`（#2029）用のツリー。空でないフォルダー（`/sub`）と空のフォルダー
/// （`/empty`）を両方持つ。
fn remove_empty_dir_tree() -> SharedTree {
    let mut t = Tree::new();
    t.insert("/".to_string(), Node::Dir);
    t.insert("/sub".to_string(), Node::Dir);
    t.insert(
        "/sub/nested.bin".to_string(),
        Node::File((0u8..200).collect()),
    );
    t.insert("/empty".to_string(), Node::Dir);
    Arc::new(Mutex::new(t))
}

/// `SSH_FXP_RMDIR` は実サーバー（テストサーバーも同じ規約）で空のときだけ通る（#2029）。
/// 子を持つフォルダーは `Err` で子を残し、空のフォルダーは `Ok(Removed)` で消える。
#[test]
fn remove_empty_dir_over_real_sftp_only_removes_an_empty_directory() {
    let (port, _server_rt) = start_server(remove_empty_dir_tree());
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

    // 子を持つフォルダーは拒む。子は残る。
    let result = fs.remove_empty_dir(Path::new("/sub"));
    assert!(result.is_err(), "空でないフォルダーを消せてはならない");
    assert!(
        fs.exists(Path::new("/sub/nested.bin")),
        "拒否された削除で子が消えてしまった"
    );

    // 空のフォルダーは消える。
    let outcome = fs
        .remove_empty_dir(Path::new("/empty"))
        .expect("空のフォルダーは消せること");
    assert_eq!(outcome, EmptyDirRemoval::Removed);
    let root = collect_directory(&fs, Path::new("/")).unwrap();
    assert!(
        !root.iter().any(|i| i.name == "empty"),
        "一覧から消えていない"
    );
}

/// 更新日時の書き換え（#1828）を実プロトコルで通す。
///
/// 見るのは「更新日時が入ったか」だけではない——`SSH_FXP_SETSTAT` はフラグの立った項目を
/// **まとめて**適用するので、更新日時を直すつもりの 1 回でファイルが切り詰められたり
/// アクセス日時が 1970 年へ飛んだりしうる。サーバーが受け取った属性そのものを突き合わせる。
#[test]
fn test_update_modified_time_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    // 種の日時が読めていること（この後の「保たれた」の対照になる）。
    let before = fs.get_item(Path::new("/upload/file.txt")).unwrap();
    assert_eq!(before.last_modified, Some(unix(SEED_MTIME)));

    let wanted = unix(1_700_000_000);
    fs.update_timestamps(
        Path::new("/upload/file.txt"),
        None,
        Some(wanted),
        None,
        None,
    )
    .expect("SFTP should accept a modified-time change");

    // 1. サーバーが受け取った属性: 更新日時は指定値、アクセス日時は**種のまま**。
    let received = received_attrs(&server_attrs, "/upload/file.txt");
    assert_eq!(received.mtime, Some(1_700_000_000));
    assert_eq!(
        received.atime,
        Some(SEED_ATIME),
        "atime must be carried over; russh-sftp writes 0 (1970-01-01) when it is None"
    );

    // 2. 更新日時以外は送らない。`size` が入れば切り詰め、`permissions` が入ればモード変更になる。
    assert_eq!(received.size, None, "SETSTAT with a size would truncate");
    assert_eq!(received.permissions, None);
    assert_eq!(received.uid, None);
    assert_eq!(received.gid, None);

    // 3. 読み戻しても同じ値。
    let after = fs.get_item(Path::new("/upload/file.txt")).unwrap();
    assert_eq!(after.last_modified, Some(wanted));
}

/// フォルダーにも効く（#1486 のフォルダー日時保持が実際に使う対象）。
#[test]
fn test_update_modified_time_applies_to_directories_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    let wanted = unix(1_600_000_000);
    fs.update_timestamps(Path::new("/upload/dir"), None, Some(wanted), None, None)
        .expect("SFTP should accept a modified-time change on a directory");

    assert_eq!(
        received_attrs(&server_attrs, "/upload/dir").mtime,
        Some(1_600_000_000)
    );
    let after = fs.get_item(Path::new("/upload/dir")).unwrap();
    assert_eq!(after.last_modified, Some(wanted));
}

/// `modified` が無い呼び出しは何も送らない（作成日時・アクセス日時は SFTP v3 に無い）。
#[test]
fn test_update_timestamps_without_modified_sends_nothing_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    let (fs, _known_hosts_dir) = connect_fs(port);

    let created = unix(1_700_000_000);
    fs.update_timestamps(
        Path::new("/upload/file.txt"),
        Some(created),
        None,
        Some(created),
        None,
    )
    .expect("a call without a modified time is a no-op, not an error");

    assert!(
        !setstat_received(&server_attrs, "/upload/file.txt"),
        "no SETSTAT should be sent when there is no modified time to write"
    );
}

/// SFTP v3 の日時は 32 ビット符号なし秒。表現できない日時は**送る前に**エラーにする（#1828）。
///
/// 丸めて送ると「設定できました」と出たうえで別の日時が入る。日時ピッカーは 2106 年より先も
/// 1970 年より前も指せるので、到達しうる。
#[test]
fn test_update_modified_time_rejects_out_of_range_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    let (fs, _known_hosts_dir) = connect_fs(port);

    // 2106-02-07T06:28:16Z（u32 の上限 +1 秒）。
    let too_far = unix_u64(u32::MAX as u64 + 1);
    let err = fs
        .update_timestamps(
            Path::new("/upload/file.txt"),
            None,
            Some(too_far),
            None,
            None,
        )
        .expect_err("timestamps beyond 2106 cannot be represented in SFTP v3");
    assert!(matches!(err, AppError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput));

    // 1969-12-31T23:59:59Z（エポック以前）。
    let before_epoch = std::time::UNIX_EPOCH - Duration::from_secs(1);
    let err = fs
        .update_timestamps(
            Path::new("/upload/file.txt"),
            None,
            Some(before_epoch),
            None,
            None,
        )
        .expect_err("timestamps before 1970 cannot be represented in SFTP v3");
    assert!(matches!(err, AppError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput));

    assert!(
        !setstat_received(&server_attrs, "/upload/file.txt"),
        "a rejected timestamp must not reach the server"
    );
}

/// **シンボリックリンクへは送らない**（PR#1836 レビュー P2）。
///
/// SFTP v3 に `lsetstat` は無く `SSH_FXP_SETSTAT` はリンクを辿るので、送れば選んだリンクではなく
/// **リンク先の実体**の日時が変わる——別ディレクトリの無関係なファイルを書き換えうる。
/// 辿るくらいなら断る。
#[test]
fn test_update_modified_time_refuses_to_follow_a_symlink_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    let err = fs
        .update_timestamps(
            Path::new("/upload/link"),
            None,
            Some(unix(1_700_000_000)),
            None,
            None,
        )
        .expect_err("a symlink target must not be touched");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");

    // 種のまま＝SETSTAT が届いていない（届いていれば mtime が指定値になる）。
    assert_eq!(
        received_attrs(&server_attrs, "/upload/link").mtime,
        Some(SEED_MTIME)
    );
}

/// **種別を確定できない応答へも送らない**（PR#1836 レビュー P2 の再確認）。
///
/// `FileAttributes::is_symlink()` は種別ビットを `permissions` から読むので、サーバーが
/// `permissions` を省くと**リンクでも `false`** を返す。「リンクを弾く」だけの実装はここを
/// 素通りし、`SETSTAT` がリンク先の実体を書き換える——上のシンボリックリンクのテストが緑でも
/// 元の欠陥はそのまま残る。日時は返しているので、失敗の理由が日時の欠落でないことも同時に示す。
#[test]
fn test_update_modified_time_refuses_when_the_type_cannot_be_determined() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    let err = fs
        .update_timestamps(
            Path::new("/upload/link-no-perms"),
            None,
            Some(unix(1_700_000_000)),
            None,
            None,
        )
        .expect_err("without a type we cannot promise the target is not a symlink");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");

    assert!(
        !setstat_received(&server_attrs, "/upload/link-no-perms"),
        "a SETSTAT must not be sent when the target might be a symlink"
    );
}

/// **アクセス日時を返さない項目へは送らない**（PR#1836 レビュー P2）。
///
/// `ACMODTIME` はアクセス日時と更新日時を対で送るフラグで、russh-sftp は `atime` が `None` でも
/// 0（1970-01-01）を書き出す。現在値を詰め直せないなら、送れば必ずアクセス日時を壊す——
/// UI は `ModifiedOnly` としてアクセス日時の欄を無効化しているのに、見えないところで別の属性が
/// 変わることになる。SFTP の属性は任意フィールドなので、日時を返さない項目は実在しうる
/// （フラグが 1 ビットなので、落ちるときはアクセス日時と更新日時が揃って落ちる）。
#[test]
fn test_update_modified_time_refuses_when_the_server_reports_no_access_time() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    let err = fs
        .update_timestamps(
            Path::new("/upload/no-atime.txt"),
            None,
            Some(unix(1_700_000_000)),
            None,
            None,
        )
        .expect_err("without a current access time the modified-only contract cannot be kept");
    assert!(matches!(err, AppError::Unsupported), "{err:?}");

    // 種のまま（両方 `None`）＝ SETSTAT が届いていない。届いていれば両方 `Some` になる。
    let received = received_attrs(&server_attrs, "/upload/no-atime.txt");
    assert_eq!(received.mtime, None, "no SETSTAT should have arrived");
    assert_eq!(received.atime, None);
}

/// 能力宣言は provider から来る（#1828）。SFTP は `ModifiedOnly`。
///
/// この宣言が `None` に戻ると、#939 のダイアログは日時欄を無効化し、#1486 のフォルダー日時保持は
/// 宛先が SFTP のとき黙って何もしなくなる。実装（`update_modified_time`）と対で固定する。
#[test]
fn test_timestamp_change_support_is_modified_only_for_sftp() {
    let (port, _server_rt) = start_server(timestamped_tree());
    let (fs, _known_hosts_dir) = connect_fs(port);
    assert_eq!(
        fs.timestamp_change_support(),
        TimestampSupport::ModifiedOnly
    );
}

/// 更新日時テスト用のツリー。ファイルとフォルダーを 1 つずつ持つ。
fn timestamped_tree() -> SharedTree {
    let mut t = Tree::new();
    t.insert("/".to_string(), Node::Dir);
    t.insert("/upload".to_string(), Node::Dir);
    t.insert("/upload/dir".to_string(), Node::Dir);
    t.insert(
        "/upload/file.txt".to_string(),
        Node::File(b"timestamped\n".to_vec()),
    );
    t.insert("/upload/link".to_string(), Node::Symlink);
    t.insert(
        "/upload/no-atime.txt".to_string(),
        Node::File(b"x".to_vec()),
    );
    // `permissions` を返さないリンク。日時は返すので「読めるのに種別が分からない」形になる。
    t.insert(
        "/upload/link-no-perms".to_string(),
        Node::Raw(FileAttributes {
            atime: Some(SEED_ATIME),
            mtime: Some(SEED_MTIME),
            ..FileAttributes::empty()
        }),
    );
    Arc::new(Mutex::new(t))
}

/// [`timestamped_tree`] の各項目へ種の日時を入れる（`stat` がこれを返す）。
fn seed_times(attrs: &SharedAttrs) {
    let seed = FileAttributes {
        atime: Some(SEED_ATIME),
        mtime: Some(SEED_MTIME),
        ..FileAttributes::empty()
    };
    let mut guard = attrs.blocking_lock();
    guard.insert("/upload/file.txt".to_string(), seed.clone());
    guard.insert("/upload/dir".to_string(), seed.clone());
    guard.insert("/upload/link".to_string(), seed);
    // 日時を返さないサーバー／項目を模す（SFTP の属性は任意フィールド）。**両方**落とすのは、
    // v3 の `ACMODTIME` がアクセス日時と更新日時をまとめて表す 1 ビットだから——「更新日時は
    // 返すがアクセス日時は返さない」は線の上に存在しない（片方だけ `Some` で組んでも、
    // russh-sftp はフラグを立てて相方を 0 として書き出す。実際それでこのテストは一度素通りした）。
    guard.insert("/upload/no-atime.txt".to_string(), FileAttributes::empty());
}

/// ホスト鍵 TOFU を済ませた接続済み FS を返す（更新日時テストの定型）。
///
/// 第 2 要素の一時ディレクトリは known_hosts の置き場。**テストの終わりまで保持すること**
/// （drop するとファイルごと消える）。
fn connect_fs(port: u16) -> (ConnectionFileSystem<SftpProvider>, tempfile::TempDir) {
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime, known_hosts.clone());
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();
    let fs = ConnectionFileSystem::new(ConnectionPool::new(
        provider,
        profile(port),
        Some(password_credential()),
    ));
    (fs, known_hosts_dir)
}

/// サーバーが `setstat` で受け取った属性を取り出す。
fn received_attrs(attrs: &SharedAttrs, path: &str) -> FileAttributes {
    attrs
        .blocking_lock()
        .get(path)
        .cloned()
        .unwrap_or_else(|| panic!("no SETSTAT was received for {path}"))
}

/// `setstat` がそのパスへ届いたか（種を入れていないツリーで使う）。
fn setstat_received(attrs: &SharedAttrs, path: &str) -> bool {
    attrs.blocking_lock().contains_key(path)
}

/// Unix 秒から [`SystemTime`](std::time::SystemTime) を作る。
fn unix(secs: u32) -> std::time::SystemTime {
    unix_u64(secs as u64)
}

fn unix_u64(secs: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(secs)
}

/// tokio ランタイムコンテキスト内（＝ UI スレッド相当）から同期 API を呼んでもパニックしない
/// （#1324）。
///
/// アプリは `#[tokio::main]` なので UI スレッドはランタイムコンテキストの中にある。そこから
/// `FileSystem` の同期 API を呼ぶ経路が実在し（`clipboardcopy` / 外部への D&D は
/// `FileSystem::get_item` を UI スレッドで同期に呼ぶ）、プロバイダーが所有ランタイムで素の
/// `Runtime::block_on` を呼ぶと「Cannot start a runtime from within a runtime」でプロセスごと
/// abort する。ここでは**プロバイダー所有とは別の**ランタイムの `block_on` の中で同期 API を
/// 呼んで同じ文脈を作り、接続・列挙・stat（プロバイダー側）と書き込み・読み取りストリーム
/// （`transfer.rs` 側）がパニックせずに完了することを確かめる。
///
/// 文脈の作り方に注意: `Runtime::enter()` では**再現しない**。`enter()` が張るのは
/// [`tokio::runtime::Handle`] だけで「このスレッドはランタイムを駆動中」フラグは立たず、
/// `Runtime::block_on` は素通りする。パニックするのは *`block_on` の中* / ワーカースレッド上
/// ——つまり `#[tokio::main]` が `rt.block_on(async { .. })` で回している UI スレッドそのもの。
#[test]
fn test_sync_api_inside_runtime_context_does_not_panic() {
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

    // ここから下が「UI スレッド」の再現。アプリ本体のランタイム（プロバイダー所有のものとは
    // 別インスタンス）の `block_on` の中で、同期 API をそのまま呼ぶ。
    let app_runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    app_runtime.block_on(async {
        // 接続（プール確立）＋列挙。
        let root = collect_directory(&fs, Path::new("/")).unwrap();
        let names: Vec<_> = root.iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["upload"]);

        // stat。`clipboardcopy` が選択項目ごとに呼ぶのがこれ（#1324 の再現点）。
        let item = fs.get_item(Path::new("/upload")).unwrap();
        assert!(item.is_dir());

        // 書き込みストリーム（`SftpWriter::write` / `flush`）。
        let payload: Vec<u8> = (0u8..250).cycle().take(3000).collect();
        {
            use std::io::Write;
            let mut writer = fs
                .open_write(
                    Path::new("/upload/in-runtime.bin"),
                    Some(payload.len() as u64),
                    None,
                    None,
                )
                .unwrap();
            writer.write_all(&payload).unwrap();
            writer.flush().unwrap();
        }

        // 読み取りストリーム（`SftpReader::read`）。
        let mut reader = fs.open_read(Path::new("/upload/in-runtime.bin")).unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
        assert_eq!(
            buf, payload,
            "bytes must round-trip inside a runtime context"
        );
    });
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
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![src_path.clone()],
        None,
        None,
        src_fs,
        PathBuf::from("/upload"),
        dest_fs.clone(),
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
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

/// 同じ SFTP の中で、衝突の相手が出所自身になるファイルを［上書き］で運んでも、出所を切り詰めず
/// 飛ばす（#2801）。SFTP の `open_write` は CREATE|TRUNCATE なので、上書きに進むと読む前に出所が
/// 0 バイトになる。
///
/// 測るのはコピー（`cross_fs_copy_items`）の結果まで。移動が出所を消すのは `Copied` 系の項目だけ
/// なので、ここで `Skipped` に返れば移動も出所を消さない——移動のジョブそのものはモックの
/// `same_instance_skips_overwriting_the_source_itself` が回す。
///
/// 落ちる条件: 同一インスタンスの「出所自身」判定が読み切る FS（WPD）に限られていて、上書きに
/// 進む（中身が 0 バイトになる／結果が `Skipped` にならない）。
#[test]
fn test_cross_fs_copy_within_sftp_skips_the_source_itself() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::tests::mocks::FixedChoiceDelegate;

    let payload: Vec<u8> = (0u8..=255).cycle().take(1000).collect();
    let tree = writable_tree();
    tree.blocking_lock()
        .insert("/upload/self.txt".to_string(), Node::File(payload.clone()));
    let (port, _server_rt) = start_server(tree.clone());
    let (fs, _known_hosts_dir) = connect_fs(port);
    let fs: Arc<dyn FileSystem> = Arc::new(fs);

    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("/upload/self.txt")],
        None,
        None,
        fs.clone(),
        PathBuf::from("/upload"),
        fs,
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("skipping the source itself is not a failure");
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "Skipped で返る（移動はこれで出所を消さない）: {:?}",
        outcomes[0].kind
    );
    assert_eq!(unfinished.len(), 1, "スキップとして一覧に載る");
    match tree.blocking_lock().get("/upload/self.txt") {
        Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "出所の中身が保たれる"),
        _ => panic!("出所が残っていない"),
    }
}

/// #2805: 出所と同じ実体へ**シンボリックリンク越し**に着く保存先（`/link` -> `/upload`）へ
/// ［上書き］で複写しても、`realpath` で解決した実パスが出所と一致するので飛ばして出所を守る。
///
/// 落ちる条件: `realpath` を引かず別物と判定して上書きに進む（SFTP の CREATE|TRUNCATE で出所が
/// 切り詰まり、結果が `Skipped` にならない）。
#[test]
fn test_cross_fs_copy_within_sftp_skips_the_source_through_a_symlink() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::tests::mocks::FixedChoiceDelegate;

    let payload: Vec<u8> = (0u8..=255).cycle().take(1000).collect();
    let tree = writable_tree();
    {
        let mut t = tree.blocking_lock();
        t.insert("/upload/self.txt".to_string(), Node::File(payload.clone()));
        t.insert("/link".to_string(), Node::Dir);
        t.insert("/link/self.txt".to_string(), Node::File(payload.clone()));
    }
    let (port, _server_rt) = start_server_with_aliases(tree.clone(), &[("/link", "/upload")]);
    let (fs, _known_hosts_dir) = connect_fs(port);
    let fs: Arc<dyn FileSystem> = Arc::new(fs);

    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("/upload/self.txt")],
        None,
        None,
        fs.clone(),
        PathBuf::from("/link"),
        fs,
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("skipping the source itself is not a failure");
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "リンク越しの出所自身も Skipped: {:?}",
        outcomes[0].kind
    );
    for path in ["/upload/self.txt", "/link/self.txt"] {
        match tree.blocking_lock().get(path) {
            Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "{path} の中身が保たれる"),
            _ => panic!("{path} が残っていない"),
        }
    }
}

/// #2805（PR#2807 レビュー P1）: **検索結果**を出所にしても、リンク越しの出所自身を飛ばす。
/// `/link`（-> `/upload`）を起点に検索した `/link/self.txt` を `/upload` へ［上書き］で運ぶ。
/// 出所 FS は検索のラッパー（`SearchFileSystem`）なので、正規化が基底へ委譲されていないと
/// 宛先側だけが解決され、出所自身と分からない。
///
/// 落ちる条件: `SearchFileSystem::canonicalize_path` が既定の恒等に落ちて上書きへ進む
/// （`Skipped` にならない）。
#[test]
fn test_cross_fs_copy_from_search_results_skips_the_source_through_a_symlink() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::domain::virtual_path::{SearchQuery, VirtualPath};
    use crate::infrastructure::search_filesystem::SearchFileSystem;
    use crate::tests::mocks::FixedChoiceDelegate;

    let payload: Vec<u8> = (0u8..=255).cycle().take(1000).collect();
    let tree = writable_tree();
    {
        let mut t = tree.blocking_lock();
        t.insert("/upload/self.txt".to_string(), Node::File(payload.clone()));
        t.insert("/link".to_string(), Node::Dir);
        t.insert("/link/self.txt".to_string(), Node::File(payload.clone()));
    }
    let (port, _server_rt) = start_server_with_aliases(tree.clone(), &[("/link", "/upload")]);
    let (fs, _known_hosts_dir) = connect_fs(port);
    let fs: Arc<dyn FileSystem> = Arc::new(fs);
    let search_fs: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
        fs.clone(),
        VirtualPath::Physical(PathBuf::from("/link")),
        SearchQuery::new("self"),
    ));

    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("/link/self.txt")],
        None,
        None,
        search_fs,
        PathBuf::from("/upload"),
        fs,
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("skipping the source itself is not a failure");
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "検索結果からでもリンク越しの出所自身は Skipped: {:?}",
        outcomes[0].kind
    );
    for path in ["/upload/self.txt", "/link/self.txt"] {
        match tree.blocking_lock().get(path) {
            Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "{path} の中身が保たれる"),
            _ => panic!("{path} が残っていない"),
        }
    }
}

/// #2805: リンク越しでも実体が**別のファイル**（`/link` -> `/other`）なら従来どおり上書きする。
///
/// 落ちる条件: リンク越しなら何でも飛ばす広すぎる判定（`/link/self.txt` が出所の payload に
/// ならない／`Skipped` になる）。
#[test]
fn test_cross_fs_copy_within_sftp_still_overwrites_a_different_file_behind_a_symlink() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::tests::mocks::FixedChoiceDelegate;

    let payload: Vec<u8> = (0u8..=255).cycle().take(1000).collect();
    let other: Vec<u8> = vec![7u8; 300];
    let tree = writable_tree();
    {
        let mut t = tree.blocking_lock();
        t.insert("/upload/self.txt".to_string(), Node::File(payload.clone()));
        t.insert("/other".to_string(), Node::Dir);
        t.insert("/other/self.txt".to_string(), Node::File(other.clone()));
        t.insert("/link".to_string(), Node::Dir);
        t.insert("/link/self.txt".to_string(), Node::File(other.clone()));
    }
    let (port, _server_rt) = start_server_with_aliases(tree.clone(), &[("/link", "/other")]);
    let (fs, _known_hosts_dir) = connect_fs(port);
    let fs: Arc<dyn FileSystem> = Arc::new(fs);

    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("/upload/self.txt")],
        None,
        None,
        fs.clone(),
        PathBuf::from("/link"),
        fs,
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("overwrite succeeds");
    assert_eq!(outcomes.len(), 1);
    assert!(
        !matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "別の実体なら飛ばさない: {:?}",
        outcomes[0].kind
    );
    match tree.blocking_lock().get("/link/self.txt") {
        Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "出所の payload で上書きされる"),
        _ => panic!("/link/self.txt が無い"),
    }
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

// ─── SSH エージェント認証（#949） ──────────────────────────────────────────

/// エージェントへ登録するテスト用クライアント鍵（使い捨て ed25519）。
const TEST_AGENT_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDrizyK3VZxWW58cuq0yI4Jp4uiJywvsWMaISHQZcGoiwAAAJgLHB7aCxwe
2gAAAAtzc2gtZWQyNTUxOQAAACDrizyK3VZxWW58cuq0yI4Jp4uiJywvsWMaISHQZcGoiw
AAAEDBNF5jrI1Ru3DirqlEUbpet2/qW8a1pVDz9xkZ2yFcvOuLPIrdVnFZbnxy6rTIjgmn
i6InLC+xYxohIdBlwaiLAAAAFG5leHRmaWxlci1hZ2VudC10ZXN0AQ==
-----END OPENSSH PRIVATE KEY-----
";

/// サーバーが許可していない別の鍵（拒否経路の検証用）。
const TEST_OTHER_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDDm+i+UKr0Ay3mNQgTk2waigjJ8W52M8B5NtZlzsvZ5wAAAJhZONNJWTjT
SQAAAAtzc2gtZWQyNTUxOQAAACDDm+i+UKr0Ay3mNQgTk2waigjJ8W52M8B5NtZlzsvZ5w
AAAECcQi8G7e+mJWVrG0pyoVSRvDEiXPBVa3pdI1LrDNW5s8Ob6L5QqvQDLeY1CBOTbBqK
CMnxbnYzwHk21mXOy9nnAAAAFW5leHRmaWxlci1hZ2VudC1vdGhlcg==
-----END OPENSSH PRIVATE KEY-----
";

/// エージェントとの往復に与える上限（テストの通常経路では到達しない十分な長さ）。
const AGENT_TIMEOUT: Duration = Duration::from_secs(10);

/// 接続を 1 本だけ供給する [`futures_core::Stream`]。`russh` のエージェントサーバー
/// （`russh::keys::agent::server::serve`）はリスナーを `Stream` として受け取るため、
/// プロセス内 duplex パイプ 1 本を「1 接続だけ受理するリスナー」として渡す。
struct OnceListener<S>(Option<S>);

impl<S: Unpin> futures_core::Stream for OnceListener<S> {
    type Item = std::io::Result<S>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(self.0.take().map(Ok))
    }
}

/// プロセス内 SSH エージェントを立て、そこへ接続した `DynAgentClient` を返す。
///
/// エージェントは空の状態で起動し、鍵は `add_identity`（エージェントプロトコル）で登録する
/// ため、鍵一覧・署名の往復が実プロトコルで走る。
async fn start_in_process_agent(keys: &[&str]) -> DynAgentClient {
    use russh::keys::agent::client::AgentClient;
    use russh::keys::agent::server;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let _ = server::serve(OnceListener(Some(server_io)), ()).await;
    });
    let mut client = AgentClient::connect(client_io).dynamic();
    for pem in keys {
        let key = decode_secret_key(pem, None).unwrap();
        client.add_identity(&key, &[]).await.unwrap();
    }
    client
}

/// テストサーバーのホスト鍵を信頼済みにした known_hosts を作る（TOFU 済みの状態を再現）。
/// プローブを介さず PEM から指紋を導くため、非同期文脈からでも安全に呼べる。
fn trusted_known_hosts(dir: &Path, port: u16) -> Arc<KnownHostsStore> {
    let store = Arc::new(KnownHostsStore::with_path(dir.join("known_hosts.json")));
    let fingerprint = decode_secret_key(TEST_HOST_KEY_PEM, None)
        .unwrap()
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    store.insert("127.0.0.1", port, &fingerprint).unwrap();
    store
}

fn public_key_of(pem: &str) -> PublicKey {
    decode_secret_key(pem, None).unwrap().public_key().clone()
}

/// 信頼済みホストへ接続したハンドルを返す（認証は行わない）。
async fn connect_trusted(port: u16, known_hosts: Arc<KnownHostsStore>) -> Handle<ClientHandler> {
    session::connect_handle(
        Arc::new(russh::client::Config::default()),
        "127.0.0.1",
        port,
        known_hosts,
        Duration::from_secs(10),
    )
    .await
    .expect("host key is trusted, so the handshake must succeed")
}

/// エージェントが持つ鍵をサーバーが許可していれば認証が通る。
#[test]
fn test_agent_auth_succeeds_with_authorized_identity() {
    let (port, _server_rt, _attrs, _attempts) =
        start_server_with_authorized_key(sample_tree(), Some(public_key_of(TEST_AGENT_KEY_PEM)));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async move {
        let mut agent = start_in_process_agent(&[TEST_AGENT_KEY_PEM]).await;
        let mut handle = connect_trusted(port, known_hosts).await;
        session::authenticate_with_agent(&mut handle, "alice", &mut agent, AGENT_TIMEOUT)
            .await
            .expect("the server authorizes the agent's key");
    });
}

/// サーバーが許可していない鍵しか持たないエージェントでは認証が失敗する
/// （成功が「常に成功する実装」ではないことを固定する）。
#[test]
fn test_agent_auth_fails_when_no_identity_is_authorized() {
    let (port, _server_rt, _attrs, _attempts) =
        start_server_with_authorized_key(sample_tree(), Some(public_key_of(TEST_AGENT_KEY_PEM)));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async move {
        let mut agent = start_in_process_agent(&[TEST_OTHER_KEY_PEM]).await;
        let mut handle = connect_trusted(port, known_hosts).await;
        let err = session::authenticate_with_agent(&mut handle, "alice", &mut agent, AGENT_TIMEOUT)
            .await
            .expect_err("the server authorizes no identity held by this agent");
        match err {
            AppError::AuthenticationError(message) => {
                assert!(
                    message
                        .to_string()
                        .contains("rejected all 1 SSH agent identities"),
                    "message should say how many identities were tried: {message}"
                );
            }
            other => panic!("expected AuthenticationError, got {other:?}"),
        }
    });
}

/// 鍵を 2 本持つエージェントでは、1 本目が拒否されても打ち切らず 2 本目で通る。
///
/// エージェントが鍵を返す順序は保証されない（russh のエージェントサーバーは `HashMap` で
/// 保持する）ため、登録順を前提にせず**実際に返ってきた順序を読んでから 2 本目を許可鍵に
/// 設定**する。サーバー側の署名検証到達回数が 2 であることが「順に試した」の観測点。
#[test]
fn test_agent_auth_tries_each_identity_in_turn() {
    let runtime = client_runtime();
    let mut agent = runtime.block_on(start_in_process_agent(&[
        TEST_AGENT_KEY_PEM,
        TEST_OTHER_KEY_PEM,
    ]));
    let identities = runtime.block_on(agent.request_identities()).unwrap();
    assert_eq!(identities.len(), 2);
    let second = identities[1].public_key().into_owned();

    let (port, _server_rt, _attrs, attempts) =
        start_server_with_authorized_key(sample_tree(), Some(second));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);

    runtime.block_on(async {
        let mut handle = connect_trusted(port, known_hosts).await;
        session::authenticate_with_agent(&mut handle, "alice", &mut agent, AGENT_TIMEOUT)
            .await
            .expect("the second identity is authorized");
    });

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "the first identity must be tried and rejected before the second succeeds"
    );
}

/// 鍵を 1 本も持たないエージェントは、認証を試みる前に「鍵が無い」と分かるエラーになる。
#[test]
fn test_agent_auth_reports_empty_agent() {
    let (port, _server_rt, _attrs, _attempts) =
        start_server_with_authorized_key(sample_tree(), Some(public_key_of(TEST_AGENT_KEY_PEM)));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async move {
        let mut agent = start_in_process_agent(&[]).await;
        let mut handle = connect_trusted(port, known_hosts).await;
        let err = session::authenticate_with_agent(&mut handle, "alice", &mut agent, AGENT_TIMEOUT)
            .await
            .expect_err("an agent with no identity cannot authenticate");
        match err {
            AppError::AuthenticationError(message) => {
                assert!(
                    message.to_string().contains("holds no identity"),
                    "message should point at the empty agent: {message}"
                );
            }
            other => panic!("expected AuthenticationError, got {other:?}"),
        }
    });
}

/// 応答しないエージェントを掴んだ場合、無期限に待たずタイムアウトする。
///
/// 接続ダイアログの事前検証は **UI スレッドを同期でブロックしたまま**この経路を通るため、
/// 上限が無いと UI がそのまま止まる。ここでは duplex の相手側を開いたまま何も書かない
/// 「沈黙するエージェント」を作って、鍵一覧の取得が期限で打ち切られることを確かめる。
#[test]
fn test_agent_auth_times_out_when_agent_never_responds() {
    let (port, _server_rt, _attrs, _attempts) =
        start_server_with_authorized_key(sample_tree(), Some(public_key_of(TEST_AGENT_KEY_PEM)));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async {
        // 相手側（`_silent`）は開いたまま何も読み書きしない。drop すると EOF になって
        // 「応答しない」ではなく「切断された」になってしまうため、束縛して生かしておく。
        let (client_io, _silent) = tokio::io::duplex(64 * 1024);
        let mut agent = russh::keys::agent::client::AgentClient::connect(client_io).dynamic();
        let mut handle = connect_trusted(port, known_hosts).await;
        let err = session::authenticate_with_agent(
            &mut handle,
            "alice",
            &mut agent,
            Duration::from_millis(300),
        )
        .await
        .expect_err("a silent agent must not block forever");
        match err {
            AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}"),
            other => panic!("expected a timeout Io error, got {other:?}"),
        }
    });
}

/// 公開鍵認証を一切許可しないサーバー（既定の [`start_server`]）でも、
/// エージェント経路は成功せずエラーになる。
#[test]
fn test_agent_auth_fails_when_server_rejects_publickey() {
    let (port, _server_rt) = start_server(sample_tree());
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async move {
        let mut agent = start_in_process_agent(&[TEST_AGENT_KEY_PEM]).await;
        let mut handle = connect_trusted(port, known_hosts).await;
        let err = session::authenticate_with_agent(&mut handle, "alice", &mut agent, AGENT_TIMEOUT)
            .await
            .expect_err("this server accepts passwords only");
        assert!(
            matches!(err, AppError::AuthenticationError(_)),
            "expected AuthenticationError, got {err:?}"
        );
    });
}
