//! End-to-end integration tests of the SFTP provider (#539).
//!
//! An **in-process SFTP server** is stood up on loopback with the server side of russh + the
//! server side of russh-sftp, and [`SftpProvider`] is verified over the real protocol. It runs in
//! the normal `cargo test` too, without an external server or a container. In addition to the read
//! route (host key TOFU → password authentication → listing → stat → download), the Phase 3
//! **write** route (mkdir → create_file → open_write → read back → rename → recursive delete, and
//! a local → SFTP cross copy) is also confirmed end to end on the same server.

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
    Attrs, Data, File as SftpFile, FileAttributes, Handle as HandleReply, Name, OpenFlags,
    SftpHandle, Status, StatusCode, Version,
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

/// The host key of the test server (a throwaway ed25519). To avoid differences between rand
/// versions, a fixed PEM is loaded instead of generating one at run time.
const TEST_HOST_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACAt72yWy9LB8PiKNzoop+O8WQC7sdN7r4V9mDcUMY+LDAAAAJg7z1SNO89U
jQAAAAtzc2gtZWQyNTUxOQAAACAt72yWy9LB8PiKNzoop+O8WQC7sdN7r4V9mDcUMY+LDA
AAAEChCdnhwVWifQlVou1r9h2tSdgE9jvz3F5MXjZrmPtvHy3vbJbL0sHw+Io3Oiin47xZ
ALux03uvhX2YNxQxj4sMAAAAE25leHRmaWxlci1zZnRwLXRlc3QBAg==
-----END OPENSSH PRIVATE KEY-----
";

// ─── The in-process SFTP server ─────────────────────────────────────────

/// An in-memory server file system. It holds directories / files keyed by path.
#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
    /// A symbolic link (`lstat` returns `LNK`. The contents are not followed, so they are not
    /// held). #1828
    Symlink,
    /// An item whose `lstat` response the test decides directly (#1828). Attributes are optional
    /// fields, so this is used to imitate a **response with missing parts** (such as not returning
    /// `permissions`) — which [`attrs_for`], which builds from the node kind, cannot express.
    Raw(FileAttributes),
}

type Tree = BTreeMap<String, Node>;

/// Shared as `Arc<Mutex<Tree>>` so that writes can be verified (the read tests do not rewrite it,
/// but the type is kept the same because they share the same mechanism).
type SharedTree = Arc<Mutex<Tree>>;

/// Holds, per path, the **attributes exactly as the server received them** in `SSH_FXP_SETSTAT`
/// (#1828).
///
/// The point is to keep the value as `FileAttributes`, making "items that were not sent stay
/// `None`" visible to the tests — if `size` or `permissions` is set, an operation that was only
/// supposed to fix the modified time truncated the file / rewrote the mode. [`SftpHandler::stat`]
/// returns the `atime` / `mtime` stored here, so reading back the written values can also be
/// checked with the same single state.
type SharedAttrs = Arc<Mutex<HashMap<String, FileAttributes>>>;

/// The access time that seeds the modified-time tests (2001-09-09T01:46:40Z).
///
/// `ACMODTIME` of `SETSTAT` is a flag that sends the access time and the modified time **as a
/// pair**, so even when only the modified time is to be changed, the current access time must be
/// read and filled back in. Seeding with a nonzero value makes an implementation that forgot to
/// fill it back in (russh-sftp writes `None` out as 0) fail red.
const SEED_ATIME: u32 = 1_000_000_000;

/// The modified time that seeds the modified-time tests (2005-03-18T01:58:31Z).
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

/// The initial tree for the write tests (only the root and the destination directory).
fn writable_tree() -> SharedTree {
    let mut t = Tree::new();
    t.insert("/".to_string(), Node::Dir);
    t.insert("/upload".to_string(), Node::Dir);
    Arc::new(Mutex::new(t))
}

/// Returns the direct children (full paths) of `path`.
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
    /// The attributes that `setstat` received (#1828).
    attrs: SharedAttrs,
    /// The only key accepted by public-key authentication (`None` means public-key
    /// authentication is never accepted). Used by the tests of SSH agent authentication (#949).
    authorized_key: Option<PublicKey>,
    /// The number of public-key authentication attempts that reached signature verification
    /// (#949. The observation point for "try the keys in order").
    publickey_attempts: Arc<AtomicUsize>,
    /// The table of aliases that `realpath` resolves (link prefix → real prefix; #2805). If empty,
    /// nothing is resolved.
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

/// The only password the test server accepts. Wrong credentials are rejected, so that both the
/// accept and reject sides of the authentication pre-validation
/// ([`SftpProvider::validate_connection`]) can be tested.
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

    /// Public-key authentication. Accepts only a key whose key material matches `authorized_key`
    /// (russh has already done the signature verification before this method, so here only "is
    /// that key permitted" is decided).
    ///
    /// `==` between `PublicKey`s also compares the comment. A key that arrives via an agent / the
    /// protocol has no comment, so, as with `authorized_keys`, it is **checked by `key_data`**.
    async fn auth_publickey(
        &mut self,
        _user: &str,
        public_key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.publickey_attempts.fetch_add(1, Ordering::SeqCst);
        if self.authorized_key.as_ref().map(|k| k.key_data())
            == Some(public_key.public_key.key_data())
        {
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

/// Recovers the path this server put into a handle: its handles are the UTF-8 paths themselves.
fn handle_path(handle: SftpHandle) -> String {
    String::from_utf8(handle.into_bytes()).expect("this server only issues UTF-8 path handles")
}

/// A read-write handler that exposes the in-memory tree over the SFTP protocol.
struct SftpHandler {
    tree: SharedTree,
    /// The attributes received by `setstat` (also reflected in the `stat` response).
    attrs: SharedAttrs,
    /// The opendir handles that have already returned their listing (the next readdir returns
    /// Eof).
    dir_read: HashSet<String>,
    /// The table of aliases that `realpath` resolves (link prefix → real prefix; #2805).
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
        // "." → "/". A prefix that matches the alias table (at a component boundary) is replaced
        // by the real prefix (#2805; the realpath of a real OpenSSH resolves links and returns
        // the result). Anything else is returned as is.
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
        // If there is a time put in by the seed / `setstat`, return it (reading back the written
        // value).
        if let Some(stored) = self.attrs.lock().await.get(&path) {
            attrs.atime = stored.atime;
            attrs.mtime = stored.mtime;
        }
        Ok(Attrs { id, attrs })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<HandleReply, Self::Error> {
        let tree = self.tree.lock().await;
        match tree.get(&path) {
            Some(Node::Dir) => {
                drop(tree);
                self.dir_read.remove(&path);
                Ok(HandleReply {
                    id,
                    handle: path.into(),
                })
            }
            _ => Err(StatusCode::NoSuchFile),
        }
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let handle = handle_path(handle);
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
    ) -> Result<HandleReply, Self::Error> {
        let mut tree = self.tree.lock().await;
        if pflags.contains(OpenFlags::WRITE) {
            // A write open. Equivalent to the `create` of CREATE|TRUNCATE. An existing directory
            // is not allowed.
            match tree.get(&filename) {
                Some(Node::Dir) => return Err(StatusCode::Failure),
                _ => {
                    if pflags.contains(OpenFlags::TRUNCATE) || !tree.contains_key(&filename) {
                        tree.insert(filename.clone(), Node::File(Vec::new()));
                    }
                }
            }
            Ok(HandleReply {
                id,
                handle: filename.into(),
            })
        } else {
            // A read open. Existing files only.
            match tree.get(&filename) {
                Some(Node::File(_)) => Ok(HandleReply {
                    id,
                    handle: filename.into(),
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
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let handle = handle_path(handle);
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
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let handle = handle_path(handle);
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
        // Only an empty directory can be deleted (the same as OpenSSH).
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

    /// `SSH_FXP_SETSTAT` (#1828). Records the received attributes **as they are**.
    ///
    /// A real server applies only the items whose flags are set, but the purpose here is to show
    /// the tests "what was sent", so they are stored without processing.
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

    async fn close(&mut self, id: u32, _handle: SftpHandle) -> Result<Status, Self::Error> {
        Ok(ok_status(id))
    }
}

/// Stands up the test server on loopback and returns `(port, a guard that keeps the runtime)`.
/// Keep the runtime alive until the test ends (dropping it stops the accept loop).
fn start_server(tree: SharedTree) -> (u16, Runtime) {
    let (port, rt, _attrs, _attempts) = start_server_with_authorized_key(tree, None);
    (port, rt)
}

/// The version of [`start_server`] with attributes. The third element lets you peek at the
/// attributes `setstat` received (#1828).
fn start_server_with_attrs(tree: SharedTree) -> (u16, Runtime, SharedAttrs) {
    let (port, rt, attrs, _attempts) = start_server_with_authorized_key(tree, None);
    (port, rt, attrs)
}

/// The version of [`start_server`] with public-key authentication. If `authorized_key` is given,
/// only that key is accepted by `publickey` authentication. The third element is the number of
/// public-key authentication attempts that reached signature verification.
fn start_server_with_authorized_key(
    tree: SharedTree,
    authorized_key: Option<PublicKey>,
) -> (u16, Runtime, SharedAttrs, Arc<AtomicUsize>) {
    start_server_full(tree, authorized_key, &[])
}

/// The version of [`start_server`] with aliases. `aliases` is `(link prefix, real prefix)`, and
/// only `realpath` resolves it (#2805; the other handlers are not changed, so a Node with the
/// same contents is placed on the alias side too to show it).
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
        // The default is 1 second. A test that checks an authentication failure would be made to
        // wait that long, so it is shortened.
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

/// The runtime on the client side (the provider).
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

/// Runs host key TOFU → listing → stat → download over the real protocol.
#[test]
fn test_end_to_end_read_over_real_sftp() {
    let (port, _server_rt) = start_server(sample_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    // TOFU: the host key is unknown the first time. Obtain it with the probe and register trust.
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .expect("host key probe should succeed");
    assert_eq!(captured.status, HostKeyStatus::New);
    assert!(captured.fingerprint.starts_with("SHA256:"));
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();

    // Build a file system that connects to the trusted host (the provider shares the same
    // known_hosts).
    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    // List the root.
    let root = collect_directory(&fs, Path::new("/")).unwrap();
    let mut names: Vec<_> = root.iter().map(|i| i.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["hello.txt", "sub"]);
    // The distinction between directory / file is obtained.
    let sub = root.iter().find(|i| i.name == "sub").unwrap();
    assert!(sub.is_dir());
    let hello = root.iter().find(|i| i.name == "hello.txt").unwrap();
    assert!(!hello.is_dir());
    assert_eq!(hello.size, 13);

    // stat.
    let item = fs.get_item(Path::new("/hello.txt")).unwrap();
    assert_eq!(item.name, "hello.txt");
    assert_eq!(item.size, 13);

    // List the subdirectory.
    let sub_items = collect_directory(&fs, Path::new("/sub")).unwrap();
    assert_eq!(sub_items.len(), 1);
    assert_eq!(sub_items[0].name, "nested.bin");
    assert_eq!(sub_items[0].size, 200);

    // Download (open_read → read everything).
    let mut reader = fs.open_read(Path::new("/hello.txt")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf, b"Hello, SFTP!\n");

    // A larger file (which can become several chunks) is also read correctly.
    let mut reader = fs.open_read(Path::new("/sub/nested.bin")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf, (0u8..200).collect::<Vec<u8>>());
}

/// A host key that differs from the recorded one is rejected by a Strict connection (tampering
/// detection).
#[test]
fn test_connect_rejects_mismatched_host_key() {
    let (port, _server_rt) = start_server(sample_tree());
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    // Deliberately register a wrong fingerprint.
    known_hosts
        .insert("127.0.0.1", port, "SHA256:bogusbogusbogus")
        .unwrap();
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    let pool = ConnectionPool::new(provider, profile(port), Some(password_credential()));
    let fs = ConnectionFileSystem::new(pool);

    // It fails on the host key mismatch at connection time (the listing is Err).
    let result = collect_directory(&fs, Path::new("/"));
    assert!(
        result.is_err(),
        "mismatched host key must be rejected, got {result:?}"
    );
}

/// Runs the write route over the real protocol: mkdir → create_file → open_write → read back →
/// rename → recursive delete.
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

    // create_dir: create a new directory.
    fs.create_dir(Path::new("/upload"), "newdir", None).unwrap();
    assert!(fs.exists(Path::new("/upload/newdir")));

    // create_file: create an empty file.
    let created = fs
        .create_file(Path::new("/upload/newdir"), "empty.txt", None)
        .unwrap();
    assert_eq!(
        created,
        std::path::PathBuf::from("/upload/newdir/empty.txt")
    );
    let stat = fs.get_item(Path::new("/upload/newdir/empty.txt")).unwrap();
    assert_eq!(stat.size, 0);

    // open_write: upload a byte sequence, read it back, and confirm it matches.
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

    // rename: rename within the same directory.
    fs.rename(Path::new("/upload/data.bin"), "renamed.bin", None)
        .unwrap();
    assert!(!fs.exists(Path::new("/upload/data.bin")));
    assert!(fs.exists(Path::new("/upload/renamed.bin")));

    // Recursive delete: delete a directory that has a file under it.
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

    // Delete a single file.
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

/// The tree for `remove_empty_dir` (#2029). It has both a non-empty folder (`/sub`) and an empty
/// folder (`/empty`).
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

/// `SSH_FXP_RMDIR` goes through only when the directory is empty on a real server (the test
/// server follows the same convention) (#2029). A folder with children is `Err` and keeps its
/// children, and an empty folder is deleted with `Ok(Removed)`.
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

    // A folder with children is refused. The children remain.
    let result = fs.remove_empty_dir(Path::new("/sub"));
    assert!(result.is_err(), "a non-empty folder must not be deleted");
    assert!(
        fs.exists(Path::new("/sub/nested.bin")),
        "the children were deleted by the refused deletion"
    );

    // An empty folder is deleted.
    let outcome = fs
        .remove_empty_dir(Path::new("/empty"))
        .expect("an empty folder must be deletable");
    assert_eq!(outcome, EmptyDirRemoval::Removed);
    let root = collect_directory(&fs, Path::new("/")).unwrap();
    assert!(
        !root.iter().any(|i| i.name == "empty"),
        "it was not removed from the listing"
    );
}

/// Runs rewriting the modified time (#1828) over the real protocol.
///
/// What is checked is not only "whether the modified time went in" — `SSH_FXP_SETSTAT` applies the
/// items whose flags are set **together**, so a single call meant only to fix the modified time
/// can truncate the file or send the access time to 1970. The attributes the server received are
/// matched as they are.
#[test]
fn test_update_modified_time_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    seed_times(&server_attrs);
    let (fs, _known_hosts_dir) = connect_fs(port);

    // The seed time can be read (it is the control for the "was kept" below).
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

    // 1. The attributes the server received: the modified time is the specified value, and the
    // access time is **still the seed**.
    let received = received_attrs(&server_attrs, "/upload/file.txt");
    assert_eq!(received.mtime, Some(1_700_000_000));
    assert_eq!(
        received.atime,
        Some(SEED_ATIME),
        "atime must be carried over; russh-sftp writes 0 (1970-01-01) when it is None"
    );

    // 2. Nothing other than the modified time is sent. If `size` were set it would truncate, and
    // if `permissions` were set it would change the mode.
    assert_eq!(received.size, None, "SETSTAT with a size would truncate");
    assert_eq!(received.permissions, None);
    assert_eq!(received.uid, None);
    assert_eq!(received.gid, None);

    // 3. Reading back gives the same value.
    let after = fs.get_item(Path::new("/upload/file.txt")).unwrap();
    assert_eq!(after.last_modified, Some(wanted));
}

/// It works on folders too (the target that the folder-time preservation of #1486 actually uses).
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

/// A call without `modified` sends nothing (SFTP v3 has no creation time or access time).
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

/// The times of SFTP v3 are 32-bit unsigned seconds. A time that cannot be represented is made an
/// error **before sending** (#1828).
///
/// Rounding and sending would show "set successfully" and then store a different date and time.
/// The date-time picker can point beyond 2106 and before 1970, so this is reachable.
#[test]
fn test_update_modified_time_rejects_out_of_range_over_real_sftp() {
    let (port, _server_rt, server_attrs) = start_server_with_attrs(timestamped_tree());
    let (fs, _known_hosts_dir) = connect_fs(port);

    // 2106-02-07T06:28:16Z (the u32 limit + 1 second).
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

    // 1969-12-31T23:59:59Z (before the epoch).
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

/// **Does not send to a symbolic link** (PR#1836 review P2).
///
/// SFTP v3 has no `lsetstat` and `SSH_FXP_SETSTAT` follows links, so sending would change the time
/// not of the selected link but of the **entity the link points to** — it could rewrite an
/// unrelated file in another directory. It refuses rather than follow.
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

    // Still the seed = SETSTAT did not arrive (if it had, mtime would be the specified value).
    assert_eq!(
        received_attrs(&server_attrs, "/upload/link").mtime,
        Some(SEED_MTIME)
    );
}

/// **Does not send to a response whose kind cannot be determined either** (a recheck of PR#1836
/// review P2).
///
/// `FileAttributes::is_symlink()` reads the kind bits from `permissions`, so if the server omits
/// `permissions` it returns **`false` even for a link**. An implementation that only "rejects
/// links" slips through here, and `SETSTAT` rewrites the entity the link points to — even if the
/// symbolic link test above is green, the original defect remains. The times are returned, so this
/// also shows at the same time that the reason for the failure is not a missing time.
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

/// **Does not send to an item for which the access time is not returned** (PR#1836 review P2).
///
/// `ACMODTIME` is a flag that sends the access time and the modified time as a pair, and
/// russh-sftp writes 0 (1970-01-01) even when `atime` is `None`. If the current value cannot be
/// filled back in, sending would certainly corrupt the access time — although the UI disables the
/// access-time field as `ModifiedOnly`, a different attribute would change out of sight. SFTP
/// attributes are optional fields, so items that do not return times can really exist (the flag is
/// one bit, so when they are missing, the access time and the modified time are missing together).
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

    // Still the seed (both `None`) = SETSTAT did not arrive. If it had, both would be `Some`.
    let received = received_attrs(&server_attrs, "/upload/no-atime.txt");
    assert_eq!(received.mtime, None, "no SETSTAT should have arrived");
    assert_eq!(received.atime, None);
}

/// The capability declaration comes from the provider (#1828). SFTP is `ModifiedOnly`.
///
/// If this declaration reverts to `None`, the dialog of #939 disables the time fields, and the
/// folder-time preservation of #1486 silently does nothing when the destination is SFTP. It is
/// pinned as a pair with the implementation (`update_modified_time`).
#[test]
fn test_timestamp_change_support_is_modified_only_for_sftp() {
    let (port, _server_rt) = start_server(timestamped_tree());
    let (fs, _known_hosts_dir) = connect_fs(port);
    assert_eq!(
        fs.timestamp_change_support(),
        TimestampSupport::ModifiedOnly
    );
}

/// The tree for the modified-time tests. It has one file and one folder.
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
    // A link that does not return `permissions`. It returns the times, so it takes the shape
    // "readable but of unknown kind".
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

/// Puts the seed times into each item of [`timestamped_tree`] (`stat` returns them).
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
    // Imitates a server / item that does not return times (SFTP attributes are optional fields).
    // **Both** are dropped because `ACMODTIME` of v3 is a single bit that stands for the access
    // time and the modified time together — "returns the modified time but not the access time"
    // does not exist on the wire (even if only one is built as `Some`, russh-sftp raises the flag
    // and writes the partner out as 0; in fact this test slipped through once because of that).
    guard.insert("/upload/no-atime.txt".to_string(), FileAttributes::empty());
}

/// Returns a connected file system with the host key TOFU already done (the boilerplate of the
/// modified-time tests).
///
/// The temporary directory in the second element is where known_hosts lives. **Keep it until the
/// end of the test** (dropping it deletes the files with it).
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

/// Takes out the attributes the server received in `setstat`.
fn received_attrs(attrs: &SharedAttrs, path: &str) -> FileAttributes {
    attrs
        .blocking_lock()
        .get(path)
        .cloned()
        .unwrap_or_else(|| panic!("no SETSTAT was received for {path}"))
}

/// Whether `setstat` reached that path (used with a tree that has no seed).
fn setstat_received(attrs: &SharedAttrs, path: &str) -> bool {
    attrs.blocking_lock().contains_key(path)
}

/// Builds a [`SystemTime`](std::time::SystemTime) from Unix seconds.
fn unix(secs: u32) -> std::time::SystemTime {
    unix_u64(secs as u64)
}

fn unix_u64(secs: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(secs)
}

/// Calling the synchronous API from inside a tokio runtime context (= equivalent to the UI
/// thread) does not panic (#1324).
///
/// The app runs under `#[tokio::main]`, so the UI thread is inside a runtime context. A route
/// that calls the synchronous API of `FileSystem` from there really exists (`clipboardcopy` / the
/// drag & drop to the outside call `FileSystem::get_item` synchronously on the UI thread), and if
/// the provider called a plain `Runtime::block_on` on its owned runtime, the whole process would
/// abort with "Cannot start a runtime from within a runtime". Here the same context is created by
/// calling the synchronous API inside the `block_on` of a runtime **separate from the one the
/// provider owns**, and it is confirmed that connecting, listing and stat (the provider side) and
/// the write and read streams (the `transfer.rs` side) complete without panicking.
///
/// Mind how the context is created: it is **not reproduced** by `Runtime::enter()`. What
/// `enter()` sets up is only the [`tokio::runtime::Handle`]; the "this thread is driving the
/// runtime" flag is not raised, and `Runtime::block_on` passes straight through. What panics is
/// *inside `block_on`* / on a worker thread — that is, the very UI thread that `#[tokio::main]`
/// runs with `rt.block_on(async { .. })`.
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

    // From here on is the reproduction of the "UI thread". Inside the `block_on` of the app's own
    // runtime (a separate instance from the one the provider owns), the synchronous API is called
    // as is.
    let app_runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    app_runtime.block_on(async {
        // Connect (establish the pool) + list.
        let root = collect_directory(&fs, Path::new("/")).unwrap();
        let names: Vec<_> = root.iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["upload"]);

        // stat. This is what `clipboardcopy` calls for each selected item (the reproduction point
        // of #1324).
        let item = fs.get_item(Path::new("/upload")).unwrap();
        assert!(item.is_dir());

        // The write stream (`SftpWriter::write` / `flush`).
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

        // The read stream (`SftpReader::read`).
        let mut reader = fs.open_read(Path::new("/upload/in-runtime.bin")).unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
        assert_eq!(
            buf, payload,
            "bytes must round-trip inside a runtime context"
        );
    });
}

/// An open_write whose cancellation token is raised is aborted at the first write.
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
    // The abort is returned as `ErrorKind::Other` (a kind that is not retried). `write_all`
    // would retry `Interrupted`, so it is not made to fall under that.
    let err = writer.write_all(b"never committed").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
}

/// Runs a local → SFTP cross-FS copy over the real protocol. Confirms that the job layer's
/// [`cross_fs_copy_items`](crate::application::job_manager::cross_fs_copy_items) bridges the
/// `open_read` of the real
/// [`LocalFileSystem`](crate::infrastructure::local_filesystem::LocalFileSystem) and the
/// `open_write` of SFTP to upload one file (this verifies the streaming route between different
/// file systems, not a same-server copy).
#[test]
fn test_cross_fs_copy_local_to_sftp() {
    use crate::application::job_manager::cross_fs_copy_items;
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use std::io::Write as _;

    // The destination: the in-process SFTP server.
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

    // The source: a temporary file on the real local file system.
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

    // It is uploaded under the same name on the SFTP side, and the bytes match.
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

/// Within the same SFTP, even when a file whose conflict counterpart is the source itself is
/// carried with [Overwrite], the source is skipped rather than truncated (#2801). The `open_write`
/// of SFTP is CREATE|TRUNCATE, so proceeding to overwrite would make the source 0 bytes before it
/// is read.
///
/// What is measured is only up to the result of the copy (`cross_fs_copy_items`). A move deletes
/// the source only for `Copied`-kind items, so if it returns `Skipped` here, a move does not
/// delete the source either — the move job itself is run by the mock's
/// `same_instance_skips_overwriting_the_source_itself`.
///
/// Failing condition: the "is the source itself" check for the same instance is limited to file
/// systems that read through (WPD), and it proceeds to overwrite (the contents become 0 bytes /
/// the result does not become `Skipped`).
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
        "returns Skipped (a move does not delete the source because of this): {:?}",
        outcomes[0].kind
    );
    assert_eq!(unfinished.len(), 1, "listed as a skip");
    match tree.blocking_lock().get("/upload/self.txt") {
        Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "the source contents are kept"),
        _ => panic!("the source does not remain"),
    }
}

/// #2805: Even when copying with [Overwrite] to a destination that reaches the same entity as the
/// source **through a symbolic link** (`/link` -> `/upload`), the real path resolved with
/// `realpath` matches the source, so it is skipped and the source is protected.
///
/// Failing condition: it does not look up `realpath`, judges them to be different things, and
/// proceeds to overwrite (the source is truncated by the CREATE|TRUNCATE of SFTP, and the result
/// does not become `Skipped`).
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
        "the source itself through the link is also Skipped: {:?}",
        outcomes[0].kind
    );
    for path in ["/upload/self.txt", "/link/self.txt"] {
        match tree.blocking_lock().get(path) {
            Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "{path} contents are kept"),
            _ => panic!("{path} does not remain"),
        }
    }
}

/// #2805 (PR#2807 review P1): Even with **search results** as the source, the source itself
/// through a link is skipped. `/link/self.txt`, found by searching from `/link` (-> `/upload`), is
/// carried to `/upload` with [Overwrite]. The source file system is the search wrapper
/// (`SearchFileSystem`), so unless the normalization is delegated to the base, only the
/// destination side gets resolved and it is not recognized as the source itself.
///
/// Failing condition: `SearchFileSystem::canonicalize_path` falls to the default identity and
/// proceeds to overwrite (the result does not become `Skipped`).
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
        "the source itself through a link is Skipped even from search results: {:?}",
        outcomes[0].kind
    );
    for path in ["/upload/self.txt", "/link/self.txt"] {
        match tree.blocking_lock().get(path) {
            Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "{path} contents are kept"),
            _ => panic!("{path} does not remain"),
        }
    }
}

/// #2805: Even through a link, if the entity is **a different file** (`/link` -> `/other`), it is
/// overwritten as before.
///
/// Failing condition: an overly broad check that skips anything behind a link (`/link/self.txt`
/// does not become the payload of the source / it becomes `Skipped`).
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
        "a different entity is not skipped: {:?}",
        outcomes[0].kind
    );
    match tree.blocking_lock().get("/link/self.txt") {
        Some(Node::File(bytes)) => assert_eq!(bytes, &payload, "overwritten by source payload"),
        _ => panic!("/link/self.txt is missing"),
    }
}

/// Confirms over the real protocol that the authentication pre-validation
/// ([`SftpProvider::validate_connection`]) returns `Ok` for correct credentials and
/// `Err(AuthenticationError)` for a wrong password. The connect dialog flow uses this result to
/// avoid saving and caching wrong credentials.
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
    // The host key is verified in Strict mode, so probe beforehand and register trust.
    let captured = provider
        .probe_host_key("127.0.0.1", port, Duration::from_secs(10))
        .unwrap();
    known_hosts
        .insert("127.0.0.1", port, &captured.fingerprint)
        .unwrap();

    // The correct password → authentication succeeds, so Ok.
    provider
        .validate_connection(
            &profile(port),
            &password_credential(),
            Duration::from_secs(10),
        )
        .expect("correct credential must validate");

    // A wrong password → the server rejects it and AuthenticationError.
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

/// A wrong password is reported with the catalog sentence, not an English literal (#2975). The
/// `AuthenticationError` carries the key, so the dialog shows the sentence of the UI language.
#[test]
fn sftp_wrong_password_uses_the_catalog_sentence() {
    use crate::domain::error::{AppError, ErrorDetail};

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

    let wrong = Credential::UsernamePassword {
        username: "alice".to_string(),
        domain: None,
        password: "wrong-password".to_string(),
    };
    let err = provider
        .validate_connection(&profile(port), &wrong, Duration::from_secs(10))
        .expect_err("wrong credential must be rejected");
    match err {
        AppError::AuthenticationError(detail @ ErrorDetail::Localized { .. }) => {
            let expected =
                ErrorDetail::with_diagnostic("error-detail-credentials-rejected", "SFTP");
            assert_eq!(detail.to_string(), expected.to_string());
        }
        other => panic!("expected a catalog AuthenticationError, got {other:?}"),
    }
}

// ─── SSH agent authentication (#949) ────────────────────────────────────

/// The client key for tests that is registered with the agent (a throwaway ed25519).
const TEST_AGENT_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDrizyK3VZxWW58cuq0yI4Jp4uiJywvsWMaISHQZcGoiwAAAJgLHB7aCxwe
2gAAAAtzc2gtZWQyNTUxOQAAACDrizyK3VZxWW58cuq0yI4Jp4uiJywvsWMaISHQZcGoiw
AAAEDBNF5jrI1Ru3DirqlEUbpet2/qW8a1pVDz9xkZ2yFcvOuLPIrdVnFZbnxy6rTIjgmn
i6InLC+xYxohIdBlwaiLAAAAFG5leHRmaWxlci1hZ2VudC10ZXN0AQ==
-----END OPENSSH PRIVATE KEY-----
";

/// Another key the server does not permit (for verifying the rejection route).
const TEST_OTHER_KEY_PEM: &str = "\
-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDDm+i+UKr0Ay3mNQgTk2waigjJ8W52M8B5NtZlzsvZ5wAAAJhZONNJWTjT
SQAAAAtzc2gtZWQyNTUxOQAAACDDm+i+UKr0Ay3mNQgTk2waigjJ8W52M8B5NtZlzsvZ5w
AAAECcQi8G7e+mJWVrG0pyoVSRvDEiXPBVa3pdI1LrDNW5s8Ob6L5QqvQDLeY1CBOTbBqK
CMnxbnYzwHk21mXOy9nnAAAAFW5leHRmaWxlci1hZ2VudC1vdGhlcg==
-----END OPENSSH PRIVATE KEY-----
";

/// The limit given to the round trips with the agent (long enough not to be reached on the normal
/// route of the tests).
const AGENT_TIMEOUT: Duration = Duration::from_secs(10);

/// A [`futures_core::Stream`] that supplies just one connection. The agent server of `russh`
/// (`russh::keys::agent::server::serve`) receives its listener as a `Stream`, so one in-process
/// duplex pipe is passed as "a listener that accepts only one connection".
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

/// Stands up an in-process SSH agent and returns a `DynAgentClient` connected to it.
///
/// The agent starts empty and the keys are registered with `add_identity` (the agent protocol),
/// so the round trips of the key list and signing run over the real protocol.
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

/// Builds a known_hosts that trusts the host key of the test server (reproducing the state after
/// TOFU). The fingerprint is derived from the PEM without going through the probe, so it is safe
/// to call even from an async context.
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

/// Returns a handle connected to the trusted host (authentication is not performed).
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

/// Authentication goes through if the server permits a key the agent holds.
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

/// Authentication fails with an agent that holds only keys the server does not permit (this pins
/// that the success is not from an "implementation that always succeeds").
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
                assert_eq!(
                    message.to_string(),
                    crate::domain::error::ErrorDetail::key_with(
                        "error-detail-ssh-agent-keys-rejected",
                        vec![("count", "1".to_string())],
                    )
                    .to_string(),
                    "message should say how many identities were tried"
                );
            }
            other => panic!("expected AuthenticationError, got {other:?}"),
        }
    });
}

/// With an agent that holds two keys, even if the first is rejected it does not give up and goes
/// through with the second.
///
/// The order in which the agent returns keys is not guaranteed (the agent server of russh holds
/// them in a `HashMap`), so, without assuming the registration order, **the order that actually
/// came back is read first and the second is set as the permitted key**. The observation point for
/// "tried in order" is that the number of times the server side reached signature verification is
/// 2.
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

/// An agent that holds no key at all gives an error that says "there is no key" before any
/// authentication is attempted.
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
                assert_eq!(
                    message.to_string(),
                    crate::domain::error::ErrorDetail::key("error-detail-ssh-agent-empty")
                        .to_string(),
                    "message should point at the empty agent"
                );
            }
            other => panic!("expected AuthenticationError, got {other:?}"),
        }
    });
}

/// If an unresponsive agent is grabbed, it times out instead of waiting indefinitely.
///
/// The pre-validation of the connect dialog goes through this route **while it blocks the UI
/// thread synchronously**, so without a limit the UI would simply freeze. Here a "silent agent"
/// is made by keeping the other side of the duplex open and writing nothing, and it is confirmed
/// that fetching the key list is cut off at the deadline.
#[test]
fn test_agent_auth_times_out_when_agent_never_responds() {
    let (port, _server_rt, _attrs, _attempts) =
        start_server_with_authorized_key(sample_tree(), Some(public_key_of(TEST_AGENT_KEY_PEM)));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = trusted_known_hosts(dir.path(), port);
    let runtime = client_runtime();

    runtime.block_on(async {
        // The other side (`_silent`) stays open and neither reads nor writes anything. Dropping it
        // would give EOF and make it "disconnected" rather than "unresponsive", so it is bound to
        // keep it alive.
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

/// Even with a server that permits no public-key authentication at all (the default
/// [`start_server`]), the agent route does not succeed and gives an error.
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

// ─── What russh's features carry (#3353) ────────────────────────────────
//
// Since russh 0.66 the algorithms and key formats are cargo features. The in-process server above
// speaks ed25519 / chacha20 with the same russh, so it stays green when a feature is dropped;
// these tests fail instead. The keys are generated at run time (they are not fixtures, so the
// secret scan has nothing to report).

/// Writes `key` as an OpenSSH private key file and loads it the way a connection does.
fn load_written_key(
    key: &russh::keys::PrivateKey,
    passphrase: Option<&str>,
) -> Result<russh::keys::PrivateKey, russh::keys::Error> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("id_test");
    let pem = key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .expect("a generated key encodes");
    std::fs::write(&path, pem.as_bytes()).expect("the key file is written");
    russh::keys::load_secret_key(&path, passphrase)
}

/// A passphrase-protected key loads (russh's `key-encryption`, which also carries PuTTY `.ppk`).
#[test]
fn a_passphrase_protected_key_loads() {
    let mut rng = rand::rng();
    let key = russh::keys::PrivateKey::random(&mut rng, russh::keys::Algorithm::Ed25519)
        .expect("an ed25519 key is generated");
    let encrypted = key
        .encrypt(&mut rng, "nextfiler-test")
        .expect("the key is encrypted");
    let loaded = load_written_key(&encrypted, Some("nextfiler-test"))
        .expect("a passphrase-protected key loads");
    assert_eq!(loaded.public_key(), key.public_key());
}

/// An ECDSA key loads (russh's `key-ecdsa`).
#[test]
fn an_ecdsa_key_loads() {
    let mut rng = rand::rng();
    let key = russh::keys::PrivateKey::random(
        &mut rng,
        russh::keys::Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        },
    )
    .expect("an ECDSA key is generated");
    let loaded = load_written_key(&key, None).expect("an ECDSA key loads");
    assert_eq!(loaded.public_key(), key.public_key());
}

/// The client offers the classic algorithms (AES, DH, ECDSA and RSA host keys) next to the hybrid
/// post-quantum ones (ML-KEM key exchange, ML-DSA host keys).
#[test]
fn the_default_algorithms_include_the_classic_and_hybrid_ones() {
    let preferred = russh::Preferred::DEFAULT;
    let kex: Vec<&str> = preferred.kex.iter().map(|name| name.as_ref()).collect();
    for name in ["mlkem768x25519-sha256", "diffie-hellman-group14-sha256"] {
        assert!(
            kex.contains(&name),
            "key exchange `{name}` is missing: {kex:?}"
        );
    }
    let ciphers: Vec<&str> = preferred.cipher.iter().map(|name| name.as_ref()).collect();
    for name in ["aes256-gcm@openssh.com", "aes128-ctr"] {
        assert!(
            ciphers.contains(&name),
            "cipher `{name}` is missing: {ciphers:?}"
        );
    }
    for algorithm in [
        russh::keys::Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        },
        russh::keys::Algorithm::Rsa {
            hash: Some(russh::keys::HashAlg::Sha256),
        },
        russh::keys::Algorithm::MlDsa44Ed25519,
    ] {
        assert!(
            preferred.key.contains(&algorithm),
            "host key algorithm `{algorithm}` is missing: {:?}",
            preferred.key
        );
    }
}
