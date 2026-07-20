//! 実 SFTP サーバー（OpenSSH / atmoz/sftp）に対するライブ検証（#539）。
//!
//! in-process サーバー（[`super::server_test`]）は russh 自身のサーバー実装が相手のため、
//! **本物の OpenSSH** 特有の挙動（readdir のフォーマット・パーミッション表現・UTF-8 名・
//! chroot 等）との相互運用は別途確認したい。本テストはローカルの開発用 SFTP サーバーへ
//! 実接続して読み取り経路を検証する。
//!
//! CI では走らせない（外部サーバー依存）ため `#[ignore]`。実行方法:
//!
//! ```text
//! # 事前に開発サーバーを起動: cd C:/tmp/sftp-devserver && docker compose up -d
//! cargo test --lib sftp_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! 期待するサーバー（`C:\tmp\sftp-devserver`, atmoz/sftp）:
//! - `127.0.0.1:2222`、ユーザー `tester` / パスワード `testpass`
//! - 固定 ed25519 ホスト鍵指紋 `SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I`
//! - `/upload` に `hello.txt`(41B) / `sub/nested.bin`(200B) / `日本語.txt`(55B)

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::{Credential, CredentialKind};
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::infrastructure::connection_filesystem::{ConnectionFileSystem, ConnectionPool};
use crate::infrastructure::sftp_filesystem::host_key::{HostKeyStatus, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 2222;
const USER: &str = "tester";
const PASSWORD: &str = "testpass";
const EXPECTED_FINGERPRINT: &str = "SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I";

fn client_runtime() -> Arc<Runtime> {
    Arc::new(
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    )
}

fn profile() -> ConnectionProfile {
    ConnectionProfile {
        scheme: "sftp".to_string(),
        host: HOST.to_string(),
        port: Some(PORT),
        path: None,
        username: Some(USER.to_string()),
        domain: None,
        display_name: None,
        credential_kind: Some(CredentialKind::UsernamePassword),
    }
}

fn credential() -> Credential {
    Credential::UsernamePassword {
        username: USER.to_string(),
        domain: None,
        password: PASSWORD.to_string(),
    }
}

#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_read_against_real_openssh() {
    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());

    // 1) TOFU プローブ: 本物の OpenSSH のホスト鍵指紋が、我々の計算と一致すること。
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    assert_eq!(captured.status, HostKeyStatus::New);
    assert_eq!(
        captured.fingerprint, EXPECTED_FINGERPRINT,
        "computed fingerprint must match the server's advertised ed25519 fingerprint"
    );
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();

    // 2) パスワード認証で接続する FS を構築。
    let pool = ConnectionPool::new(provider, profile(), Some(credential()));
    let fs = ConnectionFileSystem::new(pool);

    // 3) /upload を列挙（UTF-8 名・ディレクトリ判別・サイズ）。
    let items = collect_directory(&fs, Path::new("/upload")).unwrap();
    let names: std::collections::BTreeSet<_> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains("hello.txt"), "got {names:?}");
    assert!(names.contains("sub"), "got {names:?}");
    assert!(
        names.contains("日本語.txt"),
        "UTF-8 file name must round-trip; got {names:?}"
    );
    let sub = items.iter().find(|i| i.name == "sub").unwrap();
    assert!(sub.is_dir(), "sub must be a directory");
    let hello = items.iter().find(|i| i.name == "hello.txt").unwrap();
    assert!(!hello.is_dir());
    assert_eq!(hello.size, 41);

    // 4) サブディレクトリ列挙。
    let sub_items = collect_directory(&fs, Path::new("/upload/sub")).unwrap();
    assert_eq!(sub_items.len(), 1);
    assert_eq!(sub_items[0].name, "nested.bin");
    assert_eq!(sub_items[0].size, 200);

    // 5) stat。
    let stat = fs.get_item(Path::new("/upload/hello.txt")).unwrap();
    assert_eq!(stat.size, 41);

    // 6) ダウンロード（open_read → 全読み）。
    let mut reader = fs.open_read(Path::new("/upload/hello.txt")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf.len(), 41);
    assert!(
        buf.starts_with(b"Hello, SFTP! (nextfiler #539 dev server)"),
        "unexpected content: {:?}",
        String::from_utf8_lossy(&buf)
    );

    // 7) バイナリファイルも壊れず読める。
    let mut reader = fs.open_read(Path::new("/upload/sub/nested.bin")).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(buf.len(), 200);
}

/// 本物の OpenSSH に対する書き込み経路（Phase 3）: mkdir → open_write → 読み戻し →
/// rename → 再帰削除。テスト用の一意なサブディレクトリを `/upload` 配下に作り、最後に消して
/// サーバーを汚さない。
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_write_against_real_openssh() {
    use std::io::Write;

    let runtime = client_runtime();
    let known_hosts_dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        known_hosts_dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime.clone(), known_hosts.clone());
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();
    let pool = ConnectionPool::new(provider, profile(), Some(credential()));
    let fs = ConnectionFileSystem::new(pool);

    // 一意なテストディレクトリ（衝突・残骸を避ける）。プロセス ID を混ぜる。
    let dir = format!("/upload/nf539-write-{}", std::process::id());
    // 前回の残骸があれば消しておく（存在しなくてもよい）。
    let _ = fs.delete_items(&[PathBuf::from(&dir)], None, None, None, None);

    fs.create_dir(Path::new(&dir), None).unwrap();
    assert!(fs.exists(Path::new(&dir)));

    // open_write でアップロードし、読み戻して一致を確認する。
    let file_path = format!("{dir}/payload.bin");
    let payload: Vec<u8> = (0u8..=255).cycle().take(9000).collect();
    {
        let mut writer = fs
            .open_write(
                Path::new(&file_path),
                Some(payload.len() as u64),
                None,
                None,
            )
            .unwrap();
        writer.write_all(&payload).unwrap();
        writer.flush().unwrap();
    }
    let stat = fs.get_item(Path::new(&file_path)).unwrap();
    assert_eq!(stat.size, payload.len() as u64);
    let mut reader = fs.open_read(Path::new(&file_path)).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
    assert_eq!(
        buf, payload,
        "uploaded bytes must round-trip on real OpenSSH"
    );

    // rename（サーバーサイド POSIX rename）。
    fs.rename(Path::new(&file_path), "renamed.bin", None)
        .unwrap();
    assert!(!fs.exists(Path::new(&file_path)));
    assert!(fs.exists(Path::new(&format!("{dir}/renamed.bin"))));

    // 後片付け: 配下を持つディレクトリを再帰削除。
    fs.delete_items(&[PathBuf::from(&dir)], None, None, None, None)
        .unwrap();
    assert!(!fs.exists(Path::new(&dir)));
}
