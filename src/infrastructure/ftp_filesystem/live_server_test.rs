//! 実 FTP / FTPS サーバーに対するライブ検証（#871、`#[ignore]`・CI 非対象）。
//!
//! 公開テストサーバー `test.rebex.net`（読み取り専用、user=demo / pass=password）に対して
//! [`FtpConnections`] ホルダー経由の end-to-end フロー（プロファイル/資格情報登録 → 遅延接続 →
//! 列挙 → ダウンロード）を検証する。plain FTP と Explicit FTPS（証明書 TOFU）の双方を確認する。
//!
//! 外部ネットワーク・第三者サーバーに依存するため既定では実行しない。手動実行:
//! `cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture`

use crate::domain::credential::Credential;
use crate::domain::file_system::collect_directory;
use crate::infrastructure::ftp_filesystem::cert_trust::TrustedCertsStore;
use crate::infrastructure::ftp_filesystem::connections::FtpConnections;
use crate::infrastructure::ftp_filesystem::repository::FtpConnectionRepository;
use std::path::Path;
use std::sync::Arc;

const HOST: &str = "test.rebex.net";
const PORT: u16 = 21;
const USER: &str = "demo";
const PASS: &str = "password";

/// 一時パスのホルダー（実データディレクトリを汚さない）。
fn temp_holder() -> (tempfile::TempDir, FtpConnections) {
    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("ftp_trusted_certs.json"),
    ));
    let repo = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));
    (dir, FtpConnections::with_parts(trusted, repo))
}

fn creds() -> Credential {
    Credential::UsernamePassword {
        username: USER.to_string(),
        domain: None,
        password: PASS.to_string(),
    }
}

#[test]
#[ignore = "requires network access to test.rebex.net (public FTP test server)"]
fn live_plain_ftp_register_list_and_download() {
    let (_d, h) = temp_holder();

    // 平文 FTP は証明書手順なし。register → 遅延接続の FS を得る。
    let fs = h
        .register(HOST, PORT, USER, false, creds(), false)
        .expect("register plain ftp");

    // ルート直下に pub ディレクトリがある。
    let root = collect_directory(fs.as_ref(), Path::new("/")).expect("list root");
    let names: std::collections::BTreeSet<_> = root.iter().map(|i| i.name.as_str()).collect();
    assert!(
        names.contains("pub"),
        "root should contain 'pub'; got {names:?}"
    );

    // /pub/example に readme.txt がある。
    let example = collect_directory(fs.as_ref(), Path::new("/pub/example")).expect("list example");
    let ex_names: std::collections::BTreeSet<_> = example.iter().map(|i| i.name.as_str()).collect();
    assert!(
        ex_names.contains("readme.txt"),
        "expected readme.txt; got {ex_names:?}"
    );

    // readme.txt をダウンロードして中身を読む。
    use std::io::Read;
    let mut reader = fs
        .open_read(Path::new("/pub/example/readme.txt"))
        .expect("open readme");
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).expect("read readme");
    assert!(!buf.is_empty(), "readme.txt should not be empty");
    println!("plain FTP readme.txt: {} bytes", buf.len());
}

#[test]
#[ignore = "requires network access to test.rebex.net (public FTPS test server)"]
fn live_ftps_tofu_probe_trust_and_list() {
    let (_d, h) = temp_holder();

    // 証明書 TOFU: プローブ → 未登録なので New → 信頼登録。
    let captured = h.probe_cert(HOST, PORT).expect("probe cert");
    println!(
        "FTPS cert fingerprint: {} (status {:?})",
        captured.fingerprint, captured.status
    );
    h.trust_cert(HOST, PORT, &captured.fingerprint)
        .expect("trust cert");

    // FTPS で register → 遅延接続の FS を得る。
    let fs = h
        .register(HOST, PORT, USER, true, creds(), false)
        .expect("register ftps");

    let root = collect_directory(fs.as_ref(), Path::new("/")).expect("list root over ftps");
    let names: std::collections::BTreeSet<_> = root.iter().map(|i| i.name.as_str()).collect();
    assert!(
        names.contains("pub"),
        "ftps root should contain 'pub'; got {names:?}"
    );

    // 2 回目のプローブは Match になる（信頼登録済み）。
    let again = h.probe_cert(HOST, PORT).expect("probe cert again");
    assert_eq!(
        again.status,
        crate::infrastructure::ftp_filesystem::cert_trust::CertStatus::Match,
        "second probe should match the trusted cert"
    );
}
