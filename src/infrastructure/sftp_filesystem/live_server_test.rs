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
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{HostKeyStatus, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::provider::SftpProvider;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Builder;

const HOST: &str = "127.0.0.1";
const PORT: u16 = 2222;
const USER: &str = "tester";
const PASSWORD: &str = "testpass";
const EXPECTED_FINGERPRINT: &str = "SHA256:B6eKOpVEwIUVg4f+3+vzw/FIpm5AKcuJs3GBmgJzx1I";

fn client_runtime() -> Arc<SftpRuntime> {
    Arc::new(SftpRuntime::new(
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    ))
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

/// 本物の OpenSSH に対して更新日時の書き換え（#1828）を測る。
///
/// in-process サーバー（[`super::server_test`]）は russh 自身の実装が相手なので、
/// **実サーバーが `SSH_FXP_SETSTAT` をどう解釈するか**は測れない。ここで見るのは 2 点:
/// ①`ACMODTIME` だけを立てた SETSTAT を受け付けるか（サイズやモードを送らないことが
/// 「変更しない」と解釈されるか）②**ディレクトリにも効くか**（#1486 のフォルダー日時保持が
/// 実際に使う対象）。
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_update_modified_time_against_real_openssh() {
    let fs = connect();

    // 対象は使い捨てで作る（シードのファイルを書き換えると他のライブテストが影響を受ける）。
    let dir = PathBuf::from("/upload/nextfiler-1828");
    let file = PathBuf::from("/upload/nextfiler-1828/stamp.txt");
    let _ = fs.delete_items(std::slice::from_ref(&dir), None, None, None, None);
    fs.create_dir(Path::new("/upload"), "nextfiler-1828", None)
        .expect("create test dir");
    fs.create_file(&dir, "stamp.txt", None)
        .expect("create test file");

    // 2023-05-17T09:41:23Z。実サーバーは秒まで保つ。
    let wanted = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_684_316_483);

    // ① ファイル。サイズを送っていないので中身は失われない。
    fs.update_timestamps(&file, None, Some(wanted), None, None)
        .expect("real OpenSSH should accept an ACMODTIME-only SETSTAT");
    let after = fs.get_item(&file).expect("stat file");
    assert_eq!(after.last_modified, Some(wanted));
    assert_eq!(after.size, 0, "SETSTAT must not truncate the file");

    // ② ディレクトリ。
    fs.update_timestamps(&dir, None, Some(wanted), None, None)
        .expect("real OpenSSH should accept SETSTAT on a directory");
    assert_eq!(
        fs.get_item(&dir).expect("stat dir").last_modified,
        Some(wanted)
    );

    fs.delete_items(&[dir], None, None, None, None)
        .expect("clean up");
}

/// ホスト鍵 TOFU を済ませた接続済み FS を返す。
fn connect() -> ConnectionFileSystem<SftpProvider> {
    let runtime = client_runtime();
    // known_hosts はプロセス内のストアに載れば足りる（接続のたびに読み直さない）。
    let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
    let known_hosts = Arc::new(KnownHostsStore::with_path(
        dir.path().join("known_hosts.json"),
    ));
    let provider = SftpProvider::new(runtime, known_hosts.clone());
    let captured = provider
        .probe_host_key(HOST, PORT, Duration::from_secs(10))
        .expect("host key probe should succeed");
    known_hosts
        .insert(HOST, PORT, &captured.fingerprint)
        .unwrap();
    ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), Some(credential())))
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
    let dir_name = format!("nf539-write-{}", std::process::id());
    let dir = format!("/upload/{dir_name}");
    // 前回の残骸があれば消しておく（存在しなくてもよい）。
    let _ = fs.delete_items(&[PathBuf::from(&dir)], None, None, None, None);

    fs.create_dir(Path::new("/upload"), &dir_name, None)
        .unwrap();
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

/// #2627: 本物の OpenSSH で `create_file` が既存を変えない（O_EXCL）こと。
/// SFTPv3 の OpenSSH は既存衝突を汎用の `SSH_FX_FAILURE` で返すと見込み、実装は stat で
/// 実在を引いて `AlreadyExists` に読み替える——その読み替えがここで裏付けられる。
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 (see module docs)"]
fn live_exclusive_create_keeps_existing_content() {
    use crate::domain::error::AppError;
    use std::io::Write;

    let fs = connect();
    let name = format!("nf2627-{}.txt", std::process::id());
    let fresh = format!("nf2627-fresh-{}.txt", std::process::id());
    let existing = PathBuf::from(format!("/upload/{name}"));
    let fresh_path = PathBuf::from(format!("/upload/{fresh}"));
    let _ = fs.delete_items(
        &[existing.clone(), fresh_path.clone()],
        None,
        None,
        None,
        None,
    );

    {
        let mut writer = fs.open_write(&existing, Some(8), None, None).unwrap();
        writer.write_all(b"original").unwrap();
        writer.flush().unwrap();
    }

    let result = fs.create_file(Path::new("/upload"), &name, None);
    let content = {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut fs.open_read(&existing).unwrap(), &mut buf).unwrap();
        buf
    };
    let created = fs.create_file(Path::new("/upload"), &fresh, None);

    let _ = fs.delete_items(&[existing, fresh_path], None, None, None, None);

    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(content, b"original", "existing content must be untouched");
    assert!(created.is_ok(), "a new name must be created: {created:?}");
}

/// #2805: 本物の OpenSSH で、シンボリックリンク越しの別名へ［上書き］で運んでも出所を切り詰めず
/// 飛ばす。宛先 `/upload/2805link`（→ `2805real`）の既存 `self.txt` は出所自身だが、パスの文字列は
/// 違う——`canonicalize_path` が `realpath` で解決して初めて同一と分かる。
///
/// **リンクはこのテストでは作れない**（SFTP クライアントに symlink の口が無い）。事前にサーバー側で
/// 作っておくこと:
///
/// ```text
/// docker exec nextfiler-sftp sh -c 'cd /home/tester/upload && mkdir -p 2805real && ln -sfn 2805real 2805link && chown -R tester:users 2805real'
/// ```
///
/// 落ちる条件: `realpath` を引かずに上書きへ進み、出所が 0 バイトに切り詰まる（結果が `Skipped`
/// にならない）。
#[test]
#[ignore = "requires local SFTP dev server at 127.0.0.1:2222 with /upload/2805link -> 2805real"]
fn live_copy_through_a_symlink_skips_the_source_itself() {
    use crate::application::job_manager::{ItemOutcomeKind, cross_fs_copy_items};
    use crate::domain::file_system::ProgressInfo;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
    use crate::tests::mocks::FixedChoiceDelegate;
    use std::io::Write;

    let fs = connect();
    assert!(
        fs.get_item(Path::new("/upload/2805link"))
            .is_ok_and(|i| i.is_dir()),
        "/upload/2805link -> 2805real must exist on the server (see the doc comment)"
    );
    let name = format!("nf2805-{}.txt", std::process::id());
    let src = PathBuf::from(format!("/upload/2805real/{name}"));
    let payload = b"source-through-symlink".to_vec();
    {
        let mut writer = fs
            .open_write(&src, Some(payload.len() as u64), None, None)
            .unwrap();
        writer.write_all(&payload).unwrap();
        writer.flush().unwrap();
    }
    assert!(
        fs.exists(Path::new(&format!("/upload/2805link/{name}"))),
        "the alias must show the same file"
    );

    let fs: Arc<dyn FileSystem> = Arc::new(fs);
    let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&delegate, false);
    let progress = |_p: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![src.clone()],
        None,
        None,
        fs.clone(),
        PathBuf::from("/upload/2805link"),
        fs.clone(),
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    let content = {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut fs.open_read(&src).unwrap(), &mut buf).unwrap();
        buf
    };
    let _ = fs
        .as_writable()
        .unwrap()
        .delete_items(&[src], None, None, None, None);

    result.expect("skipping the source itself is not a failure");
    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Skipped),
        "{:?}",
        outcomes[0].kind
    );
    assert_eq!(content, payload, "the source must not be truncated");
}
