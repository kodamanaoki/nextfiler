//! 実 FTP / FTPS サーバーに対するライブ検証（#871、`#[ignore]`・CI 非対象）。
//!
//! 公開テストサーバー `test.rebex.net`（読み取り専用、user=demo / pass=password）に対して
//! [`FtpConnections`] ホルダー経由の end-to-end フロー（プロファイル/資格情報登録 → 遅延接続 →
//! 列挙 → ダウンロード）を検証する。plain FTP と Explicit FTPS（証明書 TOFU）の双方を確認する。
//!
//! 外部ネットワーク・第三者サーバーに依存するため既定では実行しない。手動実行:
//! `cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture`
//!
//! # 書き込み可能サーバー向け（#1828）
//!
//! `MFMT`（更新日時の書き換え）は rebex では測れない（読み取り専用）。**書き込める FTP
//! サーバー**を環境変数で指定したときだけ走るテストを別に置く（WebDAV(#870) / S3(#407) と
//! 同じ方式）:
//!
//! ```text
//! $env:NEXTFILER_FTP_HOST="127.0.0.1"; $env:NEXTFILER_FTP_PORT="21"
//! $env:NEXTFILER_FTP_USER="tester";    $env:NEXTFILER_FTP_PASS="testpass"
//! $env:NEXTFILER_FTP_DIR="/upload"     # 書き込めるディレクトリ（既定 "/"）
//! cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
//! ```
//!
//! 同じサーバーが Explicit FTPS なら `$env:NEXTFILER_FTP_SECURE="1"` も足すと、FTPS 専用の
//! テスト（#2901 の 0 バイト `STOR`）も走る（平文前提のテストは FTPS 必須のサーバーでは落ちる）。

use crate::domain::credential::Credential;
use crate::domain::file_system::collect_directory;
use crate::infrastructure::cert_tofu::TrustedCertsStore;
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

    // 親の LIST を名前で引く `stat`（#2162）: 実在は `Ok(true)`、不在は「全行が解析できて
    // 名前が無い」ので `Ok(false)`。`Err` なら実サーバーの LIST 行に解析できないものがある。
    assert!(
        fs.try_exists(Path::new("/pub/example/readme.txt"))
            .expect("stat readme")
    );
    assert!(
        !fs.try_exists(Path::new("/pub/example/no-such-file-2162.txt"))
            .expect("stat missing: every LIST line should parse on rebex")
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

/// 書き込み可能な実 FTP サーバーで `MFMT`（#1828）を測る。
///
/// **モックでは原理的に測れないことを 2 つ見る**: ①サーバーが `MFMT` を受け付けるか
/// （任意拡張なので実装していないサーバーが実在する）②**ディレクトリにも効くか**
/// （#1486 のフォルダー日時保持が実際に使う対象。ファイルだけ許すサーバーがある）。
///
/// 書き戻した値の確認は `LIST` 由来の一覧を通す——つまりアプリが実際に見る経路で突き合わせる。
/// ただし **`LIST` は 6 か月より古いエントリの時刻を落として年に置き換える**（`May 17  2023`）
/// ので、突き合わせは**日単位**で行う。「6 か月以内の日時」を定数で置くと、その定数が古く
/// なった日からテストが落ちる時限装置になるため、精度ではなく固定できるほうを採る。
#[test]
#[ignore = "requires a writable FTP server (set NEXTFILER_FTP_* env vars)"]
fn live_update_modified_time_over_ftp() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    let (_d, h) = temp_holder();
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            false,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftp");
    let writable = fs.as_writable().expect("FTP must be writable");

    assert_eq!(
        writable.timestamp_change_support(),
        crate::domain::file_system::TimestampSupport::ModifiedOnly,
        "FTP declares MFMT support"
    );

    // 2023-05-17T09:41:00Z。分単位で比較するため秒は 0 にしておく。
    let wanted = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_684_316_460);

    // ── ファイル ────────────────────────────────────────────────────────
    let file = join(&env.dir, "nextfiler-mfmt-test.txt");
    writable
        .create_file(Path::new(&env.dir), "nextfiler-mfmt-test.txt", None)
        .expect("create test file");
    let file_result = writable.update_timestamps(Path::new(&file), None, Some(wanted), None, None);
    println!("MFMT on file  -> {file_result:?}");
    if file_result.is_ok() {
        let got = fs
            .get_item(Path::new(&file))
            .expect("stat file")
            .last_modified;
        println!("  read back: {got:?} (wanted {wanted:?})");
        assert_eq!(
            got.map(to_days),
            Some(to_days(wanted)),
            "the server should report the timestamp we wrote"
        );
    }

    // ── ディレクトリ ────────────────────────────────────────────────────
    let dir = join(&env.dir, "nextfiler-mfmt-test-dir");
    writable
        .create_dir(Path::new(&env.dir), "nextfiler-mfmt-test-dir", None)
        .expect("create test dir");
    let dir_result = writable.update_timestamps(Path::new(&dir), None, Some(wanted), None, None);
    println!("MFMT on dir   -> {dir_result:?}");
    if dir_result.is_ok() {
        let got = fs
            .get_item(Path::new(&dir))
            .expect("stat dir")
            .last_modified;
        println!("  read back: {got:?} (wanted {wanted:?})");
    }

    // 後始末（失敗しても本体の結果は出し切ってから）。
    let _ = writable.delete_items(&[std::path::PathBuf::from(&file)], None, None, None, None);
    let _ = writable.delete_items(&[std::path::PathBuf::from(&dir)], None, None, None, None);

    // ファイルへ効かないサーバーは `Unsupported` を返すはず（黙って成功してはならない）。
    if let Err(e) = file_result {
        assert!(
            matches!(e, crate::domain::error::AppError::Unsupported),
            "an MFMT-less server must report Unsupported, got {e:?}"
        );
    }
}

/// `remove_empty_dir`（#2029）は `RMD` に乗る——子を持つディレクトリは `Err` で子を残し、空の
/// ディレクトリは `Ok(Removed)` で消える。
///
/// `RMD` が空でないディレクトリを拒むのは RFC 959 が定めているのではなく、主要サーバー
/// （vsftpd / ProFTPD / pyftpdlib / IIS）が `rmdir(2)` 相当で実装している性質なので、**実サーバーで
/// 測る**（プロセス内の FTP サーバーは無い）。実測 2026-09-12: pyftpdlib 2.2.0 は子ありで
/// `550 Directory not empty.` を返し、空にしたあとの `RMD` は 250 で通った。
#[test]
#[ignore = "requires a writable FTP server (set NEXTFILER_FTP_* env vars)"]
fn live_remove_empty_dir_over_ftp() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    let (_d, h) = temp_holder();
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            false,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftp");
    let writable = fs.as_writable().expect("FTP must be writable");

    let dir = join(&env.dir, "nextfiler-rmd-test-dir");
    let child = join(&dir, "child.txt");
    writable
        .create_dir(Path::new(&env.dir), "nextfiler-rmd-test-dir", None)
        .expect("create test dir");
    writable
        .create_file(Path::new(&dir), "child.txt", None)
        .expect("create child file");

    // 子を持つディレクトリは拒む。子は残る。
    let refused = writable.remove_empty_dir(Path::new(&dir));
    println!("RMD on non-empty dir -> {refused:?}");
    let child_survived = fs.exists(Path::new(&child));

    // 空にしてから消す。
    let _ = writable.delete_items(&[std::path::PathBuf::from(&child)], None, None, None, None);
    let removed = writable.remove_empty_dir(Path::new(&dir));
    println!("RMD on empty dir     -> {removed:?}");
    let dir_gone = !fs.exists(Path::new(&dir));

    // 後始末（拒まれずに残った場合）。
    let _ = writable.delete_items(&[std::path::PathBuf::from(&dir)], None, None, None, None);

    assert!(
        refused.is_err(),
        "a non-empty directory must not be removed"
    );
    assert!(child_survived, "the child must survive the refused RMD");
    assert_eq!(
        removed.expect("an empty directory must be removable"),
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    assert!(dir_gone, "the emptied directory must be gone");
}

/// 書き込み可能サーバーの接続情報（環境変数）。
struct LiveFtpEnv {
    host: String,
    port: u16,
    user: String,
    pass: String,
    dir: String,
}

impl LiveFtpEnv {
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_FTP_HOST").ok()?;
        Some(Self {
            host,
            port: std::env::var("NEXTFILER_FTP_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(PORT),
            user: std::env::var("NEXTFILER_FTP_USER").unwrap_or_else(|_| "anonymous".to_string()),
            pass: std::env::var("NEXTFILER_FTP_PASS").unwrap_or_default(),
            dir: std::env::var("NEXTFILER_FTP_DIR").unwrap_or_else(|_| "/".to_string()),
        })
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// `LIST` は古いエントリの時刻を持たないため、比較は日に丸めて行う。
fn to_days(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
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
        crate::infrastructure::cert_tofu::CertStatus::Match,
        "second probe should match the trusted cert"
    );
}

/// 書き込み可能な実 FTPS サーバーで、0 バイトの `STOR` がすぐ確定することを測る（#2901）。
///
/// `NEXTFILER_FTP_SECURE=1` を足したときだけ走る（証明書は TOFU のプローブで信頼する）。
/// 修正前は `create_file` と 0 バイトの `open_write` が、pyftpdlib 2.2.0（`TLS_FTPHandler`・
/// `tls_data_required=True`）に対して 30 秒止まって `TimedOut` で失敗した（実測 2026-10-31）。
/// モック（`transfer.rs` の `ftps_server`）は RST を 426 として返すだけなので、実サーバーが
/// 本当に待たないことはここで確かめる。
#[test]
#[ignore = "requires a writable FTPS server (set NEXTFILER_FTP_* env vars and NEXTFILER_FTP_SECURE=1)"]
fn live_empty_upload_over_ftps() {
    let Some(env) = LiveFtpEnv::from_env() else {
        println!("NEXTFILER_FTP_HOST is not set; skipping");
        return;
    };
    if std::env::var("NEXTFILER_FTP_SECURE").as_deref() != Ok("1") {
        println!("NEXTFILER_FTP_SECURE is not 1; skipping");
        return;
    }
    let budget = std::time::Duration::from_secs(2);
    let (_d, h) = temp_holder();
    let captured = h.probe_cert(&env.host, env.port).expect("probe cert");
    h.trust_cert(&env.host, env.port, &captured.fingerprint)
        .expect("trust cert");
    let fs = h
        .register(
            &env.host,
            env.port,
            &env.user,
            true,
            Credential::UsernamePassword {
                username: env.user.clone(),
                domain: None,
                password: env.pass.clone(),
            },
            false,
        )
        .expect("register live ftps");
    let writable = fs.as_writable().expect("FTPS must be writable");

    let created = join(&env.dir, "nextfiler-2901-create.txt");
    let started = std::time::Instant::now();
    let result = writable.create_file(Path::new(&env.dir), "nextfiler-2901-create.txt", None);
    let create_elapsed = started.elapsed();
    println!("create_file -> {result:?} in {create_elapsed:?}");
    result.expect("create_file over FTPS");

    let written = join(&env.dir, "nextfiler-2901-empty.bin");
    let started = std::time::Instant::now();
    let result = (|| -> std::io::Result<()> {
        let mut w = writable
            .open_write(Path::new(&written), Some(0), None, None)
            .map_err(std::io::Error::other)?;
        std::io::Write::flush(&mut w)
    })();
    let write_elapsed = started.elapsed();
    println!("open_write(0 bytes)+flush -> {result:?} in {write_elapsed:?}");
    result.expect("0-byte upload over FTPS");

    // 検証より先に片付ける（失敗してもサーバーに残さない）。
    let sizes: Vec<_> = [&created, &written]
        .into_iter()
        .map(|path| (path, fs.get_item(Path::new(path)).map(|item| item.size)))
        .collect();
    let _ = writable.delete_items(
        &[
            std::path::PathBuf::from(&created),
            std::path::PathBuf::from(&written),
        ],
        None,
        None,
        None,
        None,
    );
    for (path, size) in sizes {
        assert_eq!(
            size.expect("stat uploaded file"),
            0,
            "{path} should be empty"
        );
    }
    assert!(
        create_elapsed < budget,
        "create_file took {create_elapsed:?}"
    );
    assert!(
        write_elapsed < budget,
        "0-byte upload took {write_elapsed:?}"
    );
}
