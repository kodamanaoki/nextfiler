//! 実 Seafile サーバーに対するライブ検証（#2537、`#[ignore]`・CI 非対象）。
//!
//! モックサーバー（mockito）は**こちらが決めた応答**しか返さないため、ここは本物の Seafile
//! に対して end-to-end で確かめる。特に「衝突で黙って `x (1)` に改名される」「暗号化ライブラリの
//! 列挙が 200 の空配列」「`fileops` の `:` 分割」など、**実測で見つけた癖**を FS が正しく
//! 扱えているかはここでしか分からない。
//!
//! # 接続先は環境変数で与える
//!
//! S3（#407）と同じ方針。ライブラリはテストから作れないので、**あらかじめ用意したライブラリの
//! repo_id** を渡す（書き込みは `/<repo_id>/nextfiler-live-<pid>-<tag>/` 配下だけ。最後に消す）:
//!
//! ```text
//! set NEXTFILER_SEAFILE_HOST=127.0.0.1
//! set NEXTFILER_SEAFILE_PORT=8000
//! set NEXTFILER_SEAFILE_PLAIN=1                  # 指定時は seafilehttp://（平文 HTTP）
//! set NEXTFILER_SEAFILE_USER=tester@example.com
//! set NEXTFILER_SEAFILE_PASSWORD=...
//! set NEXTFILER_SEAFILE_REPO=<repo_id>           # 書き込み先ライブラリ（通常）
//! set NEXTFILER_SEAFILE_REPO2=<repo_id>          # ライブラリ跨ぎ用の 2 つ目（REPO と同名でもよい）
//! set NEXTFILER_SEAFILE_ENC_REPO=<repo_id>       # 暗号化ライブラリ（未解錠）
//! set NEXTFILER_SEAFILE_OTP_USER=...             # 任意: 2FA 有りの利用者
//! set NEXTFILER_SEAFILE_OTP_PASSWORD=...
//! set NEXTFILER_SEAFILE_OTP_KEY_HEX=...          # TOTP の鍵（hex。SHA1・30 秒・6 桁）
//! cargo test --lib seafile_filesystem::live_server_test -- --ignored --nocapture \
//!     --test-threads=1 --skip live_register_connection_for_gui
//! ```
//!
//! 環境変数が未設定なら**テストは何も検証せずに成功で抜ける**。2FA のテストは `_OTP_*` が
//! 揃っているときだけ動く。削除物はサーバー側のライブラリのごみ箱に残る（単一項目の恒久削除
//! API が無いため。Web から空にできる）。
//!
//! 通常のテストはトークンをログインで得るだけで、**実データ領域には何も書かない**。
//! [`live_register_connection_for_gui`] だけは実データ領域（接続プロファイルと DPAPI トークン）へ
//! 書くので、他のテストと混ぜず `--exact` で単独に流す。

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::seafile_filesystem::client::{SeafileClient, SeafileEndpoint};
use crate::infrastructure::seafile_filesystem::connections::{
    LoginOutcome, SeafileConnections, endpoint_profile,
};
use crate::infrastructure::seafile_filesystem::filesystem::SeafileFileSystem;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ENCRYPTED;

/// 環境変数から読んだ接続設定。
struct LiveConfig {
    host: String,
    port: u16,
    secure: bool,
    user: String,
    password: String,
    repo: String,
    repo2: String,
    enc_repo: String,
}

impl LiveConfig {
    /// 環境変数から読む。必須項目が欠けていれば `None`（テストはスキップ）。
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_SEAFILE_HOST").ok()?;
        let secure = std::env::var("NEXTFILER_SEAFILE_PLAIN").is_err();
        let port = std::env::var("NEXTFILER_SEAFILE_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| SeafileEndpoint::default_port(secure));
        Some(Self {
            host,
            port,
            secure,
            user: std::env::var("NEXTFILER_SEAFILE_USER").ok()?,
            password: std::env::var("NEXTFILER_SEAFILE_PASSWORD").ok()?,
            repo: std::env::var("NEXTFILER_SEAFILE_REPO").ok()?,
            repo2: std::env::var("NEXTFILER_SEAFILE_REPO2").ok()?,
            enc_repo: std::env::var("NEXTFILER_SEAFILE_ENC_REPO").ok()?,
        })
    }

    fn connections(&self) -> SeafileConnections {
        SeafileConnections::new()
    }

    /// ログインして API トークンを得る。
    fn token(&self) -> String {
        match self
            .connections()
            .login(
                &self.host,
                self.port,
                self.secure,
                &self.user,
                &self.password,
                None,
            )
            .expect("login")
        {
            LoginOutcome::Token(token) => token,
            LoginOutcome::OtpRequired => panic!("テスト用利用者は 2FA 無しのはず"),
        }
    }

    fn filesystem(&self) -> Arc<SeafileFileSystem> {
        let client = SeafileClient::new(
            SeafileEndpoint {
                host: self.host.clone(),
                port: self.port,
                secure: self.secure,
            },
            Some(self.token()),
        )
        .expect("failed to build the Seafile client");
        Arc::new(SeafileFileSystem::new(
            Arc::new(client),
            format!("{}:{}", self.host, self.port),
        ))
    }
}

/// 環境変数が無ければ呼び出し側がスキップする。
macro_rules! live_or_skip {
    () => {
        match LiveConfig::from_env() {
            Some(config) => config,
            None => {
                eprintln!("NEXTFILER_SEAFILE_* が未設定のためスキップします");
                return;
            }
        }
    };
}

/// 常に指定の選択を返す競合 UI。
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

/// このテスト実行専用の作業フォルダー。**破棄時（panic でも）に消す**。
struct WorkDir {
    fs: Arc<SeafileFileSystem>,
    path: PathBuf,
}

impl WorkDir {
    /// `/<repo_id>/nextfiler-live-<pid>-<tag>` を作る（テストごとに別名にして独立させる）。
    fn create(fs: &Arc<SeafileFileSystem>, repo_id: &str, tag: &str) -> Self {
        let name = format!("nextfiler-live-{}-{tag}", std::process::id());
        let parent = PathBuf::from(format!("/{repo_id}"));
        let path = writable(fs)
            .create_dir(&parent, &name, None)
            .expect("作業フォルダーの作成");
        Self {
            fs: fs.clone(),
            path,
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        mkdir(&self.fs, &self.path, name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable() {
            let _ = w.delete_items(std::slice::from_ref(&self.path), None, None, None, None);
        }
    }
}

fn writable(fs: &SeafileFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().expect("Seafile is writable")
}

fn mkdir(fs: &SeafileFileSystem, parent: &Path, name: &str) -> PathBuf {
    writable(fs)
        .create_dir(parent, name, None)
        .unwrap_or_else(|e| panic!("create_dir {name}: {e}"))
}

fn write_file(fs: &SeafileFileSystem, path: &Path, body: &[u8], hint: bool) {
    let mut writer = writable(fs)
        .open_write(path, hint.then_some(body.len() as u64), None, None)
        .expect("open_write");
    // 小さく刻んで書く（チャンネル経由のストリームを実際に通す）。
    for chunk in body.chunks(64 * 1024) {
        writer.write_all(chunk).expect("write_all");
    }
    writer.flush().expect("flush");
}

fn read_file(fs: &SeafileFileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn list(fs: &SeafileFileSystem, dir: &Path) -> Vec<FileItem> {
    collect_directory(fs, dir).expect("list_directory")
}

fn names(fs: &SeafileFileSystem, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = list(fs, dir).into_iter().map(|i| i.name).collect();
    v.sort();
    v
}

fn copy(
    fs: &SeafileFileSystem,
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .copy_items(
            srcs,
            None,
            dest_names,
            dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .map(|_| ())
}

fn mv(
    fs: &SeafileFileSystem,
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .move_items(
            srcs,
            None,
            dest_names,
            dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .map(|_| ())
}

/// RFC 6238 の TOTP（SHA1・30 秒・6 桁）。鍵は hex。
fn totp_now(key_hex: &str) -> String {
    let key = hex::decode(key_hex).expect("hex key");
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let counter = (secs / 30).to_be_bytes();
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&key).expect("hmac key");
    mac.update(&counter);
    let digest = mac.finalize().into_bytes();
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let code = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) % 1_000_000;
    format!("{code:06}")
}

/// 再現性のある疑似乱数バイト列（圧縮されにくい本文）。
fn pattern(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

// ─── 認証 ────────────────────────────────────────────────────────────

/// ログインでトークンが得られ、`ping` が通ること。誤パスワードは認証エラー。
#[test]
#[ignore]
fn live_login_returns_token_and_ping_succeeds() {
    let config = live_or_skip!();
    let connections = config.connections();
    let token = config.token();
    assert_eq!(token.len(), 40, "トークンは 40 桁 hex: {token}");
    connections
        .probe_auth(&config.host, config.port, config.secure, &token)
        .expect("probe_auth");

    let err = connections
        .login(
            &config.host,
            config.port,
            config.secure,
            &config.user,
            "definitely-wrong-password",
            None,
        )
        .expect_err("誤パスワードは拒否される");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );

    let err = connections
        .probe_auth(&config.host, config.port, config.secure, &"0".repeat(40))
        .expect_err("無効トークンは拒否される");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );
}

/// 2FA: OTP 無しは `OtpRequired`、誤 OTP は認証エラー、正しい OTP でトークン。
#[test]
#[ignore]
fn live_login_two_factor() {
    let config = live_or_skip!();
    let (Ok(user), Ok(password), Ok(key)) = (
        std::env::var("NEXTFILER_SEAFILE_OTP_USER"),
        std::env::var("NEXTFILER_SEAFILE_OTP_PASSWORD"),
        std::env::var("NEXTFILER_SEAFILE_OTP_KEY_HEX"),
    ) else {
        eprintln!("NEXTFILER_SEAFILE_OTP_* が未設定のためスキップします");
        return;
    };
    let connections = config.connections();
    let login = |otp: Option<&str>| {
        connections.login(
            &config.host,
            config.port,
            config.secure,
            &user,
            &password,
            otp,
        )
    };

    assert_eq!(
        login(None).expect("OTP 無しはエラーでなく OtpRequired"),
        LoginOutcome::OtpRequired
    );
    // 現在値と被らない値を誤 OTP にする。
    let current = totp_now(&key);
    let wrong = if current == "000000" {
        "111111"
    } else {
        "000000"
    };
    let err = login(Some(wrong)).expect_err("誤 OTP は拒否される");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );

    match login(Some(&totp_now(&key))).expect("正しい OTP") {
        LoginOutcome::Token(token) => assert_eq!(token.len(), 40),
        other => panic!("トークンが返ること: {other:?}"),
    }
}

// ─── ライブラリ一覧 ──────────────────────────────────────────────────

/// **同名のライブラリが path 違いの別行で出る**こと。暗号化ライブラリには ENCRYPTED 属性。
#[test]
#[ignore]
fn live_root_lists_same_name_libraries_as_distinct_rows() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let rows = list(&fs, Path::new("/"));
    assert!(rows.iter().all(|r| r.is_dir()), "ライブラリはフォルダー行");

    let repo = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.repo)))
        .expect("REPO が一覧に出る");
    let repo2 = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.repo2)))
        .expect("REPO2 が一覧に出る");
    if config.repo != config.repo2 {
        assert_eq!(repo.name, repo2.name, "検証用の 2 ライブラリは同名のはず");
        assert_ne!(repo.path, repo2.path, "同名でも path で区別される");
    }
    let same_name = rows.iter().filter(|r| r.name == repo.name).count();
    assert!(same_name >= 2, "同名行が潰れずに並ぶこと: {same_name}");

    let enc = rows
        .iter()
        .find(|r| r.path == Path::new(&format!("/{}", config.enc_repo)))
        .expect("暗号化ライブラリが一覧に出る");
    assert_ne!(
        enc.attributes & FILE_ATTRIBUTE_ENCRYPTED.0,
        0,
        "暗号化ライブラリに ENCRYPTED 属性"
    );
    assert_eq!(repo.attributes & FILE_ATTRIBUTE_ENCRYPTED.0, 0);
}

/// **暗号化ライブラリは 200 の空配列を「空フォルダー」として返さずエラーにする**こと。
#[test]
#[ignore]
fn live_encrypted_library_is_refused() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    // メタをキャッシュする前と後の両方で拒否する。
    let enc_path = PathBuf::from(format!("/{}", config.enc_repo));
    let err = collect_directory(fs.as_ref(), &enc_path).expect_err("空一覧を返さずエラー");
    eprintln!("暗号化ライブラリ(キャッシュ無し): {err}");
    let _ = list(&fs, Path::new("/"));
    let err = collect_directory(fs.as_ref(), &enc_path).expect_err("空一覧を返さずエラー");
    eprintln!("暗号化ライブラリ(一覧後): {err}");
    let err = collect_directory(fs.as_ref(), &enc_path.join("sub")).expect_err("配下もエラー");
    eprintln!("暗号化ライブラリ配下: {err}");

    assert!(
        writable(&fs)
            .create_dir(&enc_path, "nextfiler-live-must-not-exist", None)
            .is_err(),
        "暗号化ライブラリへの書き込みは拒否"
    );
    assert!(
        writable(&fs)
            .open_write(&enc_path.join("x.txt"), Some(1), None, None)
            .is_err(),
        "暗号化ライブラリへの open_write は拒否"
    );
}

// ─── 書き込み・往復 ──────────────────────────────────────────────────

/// 往復。日本語・空白・`&+#%`・`(1)` を含む名前、数 MB、size_hint の有り／無し。
#[test]
#[ignore]
fn live_round_trip_upload_and_download() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "roundtrip");
    assert!(fs.get_item(&work.path).expect("get_item").is_dir());

    let cases = [
        (
            "日本語 ファイル & + # % (1).bin",
            3 * 1024 * 1024 + 123,
            true,
        ),
        ("a b&c+d#e%f.txt", 1500, false),
        ("plain (1).txt", 5 * 1024 * 1024 + 7, false),
        ("資料 メモ.txt", 10, true),
    ];
    for (name, len, hint) in cases {
        let body = pattern(len);
        let path = work.join(name);
        write_file(&fs, &path, &body, hint);
        let item = fs.get_item(&path).expect("get_item");
        assert_eq!(item.size, len as u64, "{name}: サイズ");
        let downloaded = read_file(&fs, &path);
        assert!(downloaded == body, "{name}: 内容がバイト単位で一致すること");
    }
    let mut expected: Vec<String> = cases.iter().map(|c| c.0.to_string()).collect();
    expected.sort();
    assert_eq!(names(&fs, &work.path), expected, "一覧で名前が復元される");

    // 同じ名前への再書き込みは上書き（`x (1)` が増えない）。
    write_file(&fs, &work.join("a b&c+d#e%f.txt"), b"second", true);
    assert_eq!(read_file(&fs, &work.join("a b&c+d#e%f.txt")), b"second");
    assert_eq!(names(&fs, &work.path), expected, "上書きで別名が増えない");
}

/// **0 バイトのファイルでも実体が作られること**。
#[test]
#[ignore]
fn live_zero_byte_file_is_created() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "zero");
    for hint in [true, false] {
        let name = if hint {
            "empty-hint.bin"
        } else {
            "empty-nohint.bin"
        };
        let path = work.join(name);
        write_file(&fs, &path, b"", hint);
        assert!(fs.exists(&path), "{name}: 0 バイトでも実体が作られること");
        assert_eq!(fs.get_item(&path).expect("get_item").size, 0);
        assert_eq!(read_file(&fs, &path), b"");
    }
}

/// **flush せずに drop したアップロードは既存ファイルの中身を壊さない**こと。
#[test]
#[ignore]
fn live_aborted_upload_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "abort");
    let path = work.join("keep.txt");
    write_file(&fs, &path, b"original content", true);

    for hint in [None, Some(4 * 1024 * 1024u64)] {
        let mut writer = writable(&fs)
            .open_write(&path, hint, None, None)
            .expect("open_write");
        writer.write_all(&pattern(256 * 1024)).expect("write_all");
        drop(writer); // flush しない＝確定しない
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(
            read_file(&fs, &path),
            b"original content",
            "中断した書き込みで既存の中身が変わらない (hint={hint:?})"
        );
        assert_eq!(names(&fs, &work.path), vec!["keep.txt"], "別名も増えない");
    }

    // 新規ファイルへの中断書き込みは何も作らない。
    let ghost = work.join("ghost.txt");
    let mut writer = writable(&fs)
        .open_write(&ghost, None, None, None)
        .expect("open_write");
    writer.write_all(b"partial").expect("write_all");
    drop(writer);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        !fs.exists(&ghost),
        "確定されなかった新規ファイルは作られない"
    );
}

// ─── 作成・改名 ──────────────────────────────────────────────────────

/// **既存名への作成・改名は `AlreadyExists`** で、サーバーに `x (1)` が増えないこと。
/// 大小だけ違う改名は通る（サーバーは大小を区別する）。
#[test]
#[ignore]
fn live_create_and_rename_reject_existing_names() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "names");
    let w = writable(&fs);

    let dir = work.mkdir("x");
    let err = w
        .create_dir(&work.path, "x", None)
        .expect_err("既存フォルダー名");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    write_file(&fs, &work.join("f.txt"), b"f", true);
    let err = w
        .create_file(&work.path, "f.txt", None)
        .expect_err("既存ファイル名");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    let err = w
        .create_file(&work.path, "x", None)
        .expect_err("フォルダーと同名");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    write_file(&fs, &work.join("g.txt"), b"g", true);
    let err = w
        .rename(&work.join("g.txt"), "f.txt", None)
        .expect_err("既存名へ改名");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    let err = w
        .rename(&dir, "f.txt", None)
        .expect_err("フォルダーを既存ファイル名へ");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    assert_eq!(
        names(&fs, &work.path),
        vec!["f.txt", "g.txt", "x"],
        "サーバーに `x (1)` 等が増えていない"
    );
    assert_eq!(
        read_file(&fs, &work.join("g.txt")),
        b"g",
        "改名失敗で中身は無傷"
    );

    // 新規作成と改名の正常系。
    let created = w
        .create_file(&work.path, "new.txt", None)
        .expect("create_file");
    assert!(fs.exists(&created));
    w.rename(&created, "renamed.txt", None).expect("rename");
    assert!(!fs.exists(&created) && fs.exists(&work.join("renamed.txt")));

    // 大小だけの改名（ファイル・フォルダー）。
    w.rename(&work.join("g.txt"), "G.txt", None)
        .expect("大小だけの改名(file)");
    w.rename(&dir, "X", None).expect("大小だけの改名(dir)");
    assert_eq!(
        names(&fs, &work.path),
        vec!["G.txt", "X", "f.txt", "renamed.txt"]
    );
}

/// **排他的作成（#2627）**: 既存 "original" への `create_file` は `AlreadyExists` で、中身が変わらず、
/// サーバーが自動改名した `(1)` も残らない。新規名は成功する。
#[test]
#[ignore]
fn live_exclusive_create_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "excl");
    let w = writable(&fs);
    assert!(w.supports_exclusive_create());

    let path = work.join("e.txt");
    write_file(&fs, &path, b"original", true);
    let err = w
        .create_file(&work.path, "e.txt", None)
        .expect_err("既存名");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    assert_eq!(read_file(&fs, &path), b"original", "既存の中身は不変");
    assert_eq!(
        names(&fs, &work.path),
        vec!["e.txt"],
        "自動改名された `(1)` が残っていない"
    );

    let created = w
        .create_file(&work.path, "fresh.txt", None)
        .expect("新規名は成功");
    assert!(fs.exists(&created));
    assert_eq!(names(&fs, &work.path), vec!["e.txt", "fresh.txt"]);
}

// ─── コピー・移動 ────────────────────────────────────────────────────

/// 衝突の解決: 衝突なし／Skip／KeepBoth／上書き（ファイル）／上書き（フォルダー）。
#[test]
#[ignore]
fn live_copy_resolves_conflicts() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "conflicts");
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");
    write_file(&fs, &src.join("x.txt"), b"new content", true);

    // 衝突なし。
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"new content");
    assert_eq!(names(&fs, &dst), vec!["x.txt"]);

    // Skip: 既存が保たれ、別名も増えない。
    write_file(&fs, &dst.join("x.txt"), b"existing", true);
    copy(&fs, &[src.join("x.txt")], None, &dst, OverwriteChoice::Skip).expect("skip");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"existing");
    assert_eq!(names(&fs, &dst), vec!["x.txt"]);

    // KeepBoth: 両方残る。
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::KeepBoth,
    )
    .expect("keep both");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"existing");
    let after_keep = names(&fs, &dst);
    assert_eq!(after_keep.len(), 2, "両方残る: {after_keep:?}");
    let kept = after_keep.iter().find(|n| *n != "x.txt").unwrap();
    assert_eq!(read_file(&fs, &dst.join(kept)), b"new content");

    // 上書き（ファイル）: 内容が新しい方になり、`x (1)` が残らない。
    copy(
        &fs,
        &[src.join("x.txt")],
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect("overwrite");
    assert_eq!(read_file(&fs, &dst.join("x.txt")), b"new content");
    assert_eq!(
        names(&fs, &dst),
        after_keep,
        "上書きで `x (1)` 等の着地物が残らない"
    );

    // 上書き（フォルダー）: 未対応。何も壊れない。
    let sub_src = work.mkdir("sub_src");
    write_file(&fs, &sub_src.join("in.txt"), b"in", true);
    let sub_dst = mkdir(&fs, &dst, "sub_src");
    write_file(&fs, &sub_dst.join("keep.txt"), b"keep", true);
    let err = copy(
        &fs,
        std::slice::from_ref(&sub_src),
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect_err("フォルダー上書きは未対応");
    assert!(
        matches!(err, AppError::OverwriteUnsupported(_)),
        "got {err:?}"
    );
    assert_eq!(read_file(&fs, &sub_dst.join("keep.txt")), b"keep");
    assert_eq!(names(&fs, &sub_dst), vec!["keep.txt"]);

    // 出所の存在確認: 無い出所は成功を装わずエラー。
    let err = copy(
        &fs,
        &[src.join("nope.txt")],
        None,
        &dst,
        OverwriteChoice::Overwrite,
    )
    .expect_err("無い出所");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// ライブラリ跨ぎの移動（フォルダーごと）。出所から消える。
#[test]
#[ignore]
fn live_move_across_libraries() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work1 = WorkDir::create(&fs, &config.repo, "mv-src");
    let work2 = WorkDir::create(&fs, &config.repo2, "mv-dst");

    let tree = work1.mkdir("tree");
    let nested = mkdir(&fs, &tree, "nested");
    write_file(&fs, &tree.join("top.txt"), b"top", true);
    write_file(&fs, &nested.join("deep.txt"), b"deep", false);
    write_file(&fs, &work1.join("single.txt"), b"single", true);

    mv(
        &fs,
        &[tree.clone(), work1.join("single.txt")],
        None,
        &work2.path,
        OverwriteChoice::Cancel,
    )
    .expect("move_items");

    assert!(!fs.exists(&tree), "出所から消えること");
    assert!(!fs.exists(&work1.join("single.txt")));
    assert_eq!(read_file(&fs, &work2.join("tree/top.txt")), b"top");
    assert_eq!(read_file(&fs, &work2.join("tree/nested/deep.txt")), b"deep");
    assert_eq!(read_file(&fs, &work2.join("single.txt")), b"single");
    assert_eq!(names(&fs, &work2.path), vec!["single.txt", "tree"]);

    // コピーもライブラリ跨ぎで出所が残る。
    copy(
        &fs,
        &[work2.join("tree")],
        None,
        &work1.path,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert!(fs.exists(&work2.join("tree/top.txt")), "コピーは出所を残す");
    assert_eq!(read_file(&fs, &work1.join("tree/nested/deep.txt")), b"deep");
}

/// 同じ親フォルダー内の上書き移動（`dest_names` による別名への移動）。出所は宛先の中身に
/// 置き換わり、余計な `(1)` 名の物は残らない。
#[test]
#[ignore]
fn live_same_parent_overwrite_move() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "mv-same-parent");
    write_file(&fs, &work.join("a.txt"), b"new", true);
    write_file(&fs, &work.join("b.txt"), b"old", true);

    mv(
        &fs,
        &[work.join("a.txt")],
        Some(&[Some("b.txt".to_string())]),
        &work.path,
        OverwriteChoice::Overwrite,
    )
    .expect("同じ親での上書き移動");

    assert_eq!(names(&fs, &work.path), vec!["b.txt"]);
    assert_eq!(read_file(&fs, &work.join("b.txt")), b"new");
}

/// 自分自身・自分の配下へのコピー／移動は API を呼ぶ前に弾かれ、何も増えない。
#[test]
#[ignore]
fn live_copy_into_self_is_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "self");
    let tree = work.mkdir("tree");
    let inner = mkdir(&fs, &tree, "inner");
    write_file(&fs, &tree.join("a.txt"), b"a", true);

    for (label, dest) in [("自分自身", tree.clone()), ("配下", inner.clone())] {
        let err = copy(
            &fs,
            std::slice::from_ref(&tree),
            None,
            &dest,
            OverwriteChoice::KeepBoth,
        )
        .expect_err(label);
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "copy {label}: {err:?}"
        );
        let err = mv(
            &fs,
            std::slice::from_ref(&tree),
            None,
            &dest,
            OverwriteChoice::KeepBoth,
        )
        .expect_err(label);
        assert!(
            matches!(err, AppError::InvalidPath(_)),
            "move {label}: {err:?}"
        );
    }
    assert_eq!(names(&fs, &work.path), vec!["tree"]);
    assert_eq!(names(&fs, &tree), vec!["a.txt", "inner"]);
    assert!(names(&fs, &inner).is_empty(), "配下に増殖していない");
}

/// `dest_names`（集中複写相当）。別フォルダーへ別名でコピー、**同じ親での別名コピー／移動**。
#[test]
#[ignore]
fn live_copy_with_dest_name() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "destname");
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");
    write_file(&fs, &src.join("a.txt"), b"a-content", true);
    write_file(&fs, &src.join("b.txt"), b"b-content", true);
    let folder = mkdir(&fs, &src, "dir");
    write_file(&fs, &folder.join("in.txt"), b"in", true);

    // 別フォルダーへ別名でコピー（ファイル・フォルダー）。
    let dn = |s: &str| Some(s.to_string());
    copy(
        &fs,
        &[src.join("a.txt"), folder.clone()],
        Some(&[dn("a-copy.txt"), dn("dir-copy")]),
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("dest_names でコピー");
    assert_eq!(read_file(&fs, &dst.join("a-copy.txt")), b"a-content");
    assert_eq!(read_file(&fs, &dst.join("dir-copy/in.txt")), b"in");
    assert_eq!(names(&fs, &dst), vec!["a-copy.txt", "dir-copy"]);
    assert!(fs.exists(&src.join("a.txt")), "コピーは出所を残す");

    // 同じ親フォルダーの中で別名コピー（サーバーは `a (1).txt` で着地 → 改名される）。
    copy(
        &fs,
        &[src.join("a.txt")],
        Some(&[dn("a-twin.txt")]),
        &src,
        OverwriteChoice::Cancel,
    )
    .expect("同じ親での別名コピー");
    assert_eq!(read_file(&fs, &src.join("a-twin.txt")), b"a-content");
    assert_eq!(
        names(&fs, &src),
        vec!["a-twin.txt", "a.txt", "b.txt", "dir"],
        "着地用の `a (1).txt` が残らない"
    );

    // 同じ親フォルダーの中で dest_names により別名へ移動（＝改名相当）。
    let result = mv(
        &fs,
        &[src.join("b.txt")],
        Some(&[dn("b-moved.txt")]),
        &src,
        OverwriteChoice::Cancel,
    );
    eprintln!("同一親での dest_names 移動: {result:?}");
    eprintln!("  移動後の src: {:?}", names(&fs, &src));
    result.expect("同じ親での dest_names 移動");
    assert!(!fs.exists(&src.join("b.txt")), "元の名前は消える");
    assert_eq!(read_file(&fs, &src.join("b-moved.txt")), b"b-content");
    assert_eq!(
        names(&fs, &src),
        vec!["a-twin.txt", "a.txt", "b-moved.txt", "dir"]
    );
}

// ─── 削除・ライブラリ単位の操作 ──────────────────────────────────────

/// ファイル・フォルダー（中身つき）の削除。無い物は成功を装わずエラー。
#[test]
#[ignore]
fn live_deletes_files_and_folders() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = WorkDir::create(&fs, &config.repo, "delete");
    let w = writable(&fs);

    let tree = work.mkdir("tree");
    let sub = mkdir(&fs, &tree, "sub");
    write_file(&fs, &tree.join("a.txt"), b"a", true);
    write_file(&fs, &sub.join("b.txt"), b"b", true);
    write_file(&fs, &work.join("single.txt"), b"s", true);

    w.delete_items(
        &[work.join("single.txt"), tree.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("delete_items");
    assert!(!fs.exists(&work.join("single.txt")));
    assert!(!fs.exists(&tree), "フォルダーごと消える");
    assert!(!fs.exists(&sub.join("b.txt")), "配下も消える");
    assert!(names(&fs, &work.path).is_empty());

    // 同名で作り直せる（ごみ箱に残っていても名前は空く）。
    mkdir(&fs, &work.path, "tree");
    assert_eq!(
        names(&fs, &work.path),
        vec!["tree"],
        "`tree (1)` にならない"
    );

    let err = w
        .delete_items(&[work.join("missing.txt")], None, None, None, None)
        .expect_err("無い物の削除");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// ライブラリ単位の作成・削除・改名・ルートへの転送は理由の分かるエラーで止まり、何も変わらない。
#[test]
#[ignore]
fn live_library_level_operations_are_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let w = writable(&fs);
    let before = names(&fs, Path::new("/"));
    let repo_path = PathBuf::from(format!("/{}", config.repo));

    let check = |label: &str, err: AppError| {
        let text = err.to_string();
        eprintln!("{label}: {text}");
        assert!(
            text.to_lowercase().contains("librar"),
            "{label}: 理由が分かること: {text}"
        );
    };
    check(
        "create_dir at root",
        w.create_dir(Path::new("/"), "nextfiler-live-lib", None)
            .expect_err("ルートでの作成"),
    );
    check(
        "create_file at root",
        w.create_file(Path::new("/"), "x.txt", None)
            .expect_err("ルートでのファイル作成"),
    );
    check(
        "delete library",
        w.delete_items(std::slice::from_ref(&repo_path), None, None, None, None)
            .expect_err("ライブラリの削除"),
    );
    check(
        "rename library",
        w.rename(&repo_path, "renamed-lib", None)
            .expect_err("ライブラリの改名"),
    );
    let work = WorkDir::create(&fs, &config.repo, "libops");
    write_file(&fs, &work.join("f.txt"), b"f", true);
    check(
        "copy into root",
        copy(
            &fs,
            &[work.join("f.txt")],
            None,
            Path::new("/"),
            OverwriteChoice::Cancel,
        )
        .expect_err("ルートへのコピー"),
    );
    check(
        "move into root",
        mv(
            &fs,
            &[work.join("f.txt")],
            None,
            Path::new("/"),
            OverwriteChoice::Cancel,
        )
        .expect_err("ルートへの移動"),
    );
    check(
        "copy a library",
        copy(
            &fs,
            std::slice::from_ref(&repo_path),
            None,
            &work.path,
            OverwriteChoice::Cancel,
        )
        .expect_err("ライブラリ自身のコピー"),
    );
    assert!(fs.exists(&work.join("f.txt")));
    assert_eq!(names(&fs, Path::new("/")), before, "ライブラリ一覧は不変");
}

// ─── GUI 検証の下ごしらえ ────────────────────────────────────────────

/// 接続プロファイルと API トークンを**実際の保存先へ**登録する（GUI 検証用）。
///
/// 接続ダイアログは自己描画のコントロールを含み合成キー入力が届かないため、GUI から
/// `seafilehttp://` を開く検証にはあらかじめ登録済みの接続が要る。このテストを走らせてから
/// アプリを `seafilehttp://USER@host:port/` で起動する。
///
/// **他のテストと違い実データ領域へ書く**（プロファイル JSON と DPAPI のトークン）ので、
/// 通常の一括実行からは `--skip live_register_connection_for_gui` で外し、`--exact` で単独に
/// 流す。環境変数が揃っているときだけ動く。
#[test]
#[ignore]
fn live_register_connection_for_gui() {
    let config = live_or_skip!();
    let connections = SeafileConnections::new();
    let token = config.token();
    connections
        .probe_auth(&config.host, config.port, config.secure, &token)
        .expect("probe_auth（トークンの事前検証）");
    let profile = endpoint_profile(&config.host, config.port, &config.user, config.secure);
    connections
        .register(
            &profile,
            Credential::ApiToken {
                username: config.user.clone(),
                token,
            },
            true,
        )
        .expect("register");

    // 登録直後に、キャッシュを介さない経路（別インスタンス）で解決できること
    // ＝ プロファイル JSON と DPAPI トークンが実際に永続化されている。
    let fresh = SeafileConnections::new();
    let fs = fresh
        .resolve(&config.host, config.port, &config.user, config.secure)
        .expect("保存済みプロファイル／トークンから解決できること");
    let libraries = collect_directory(fs.as_ref(), Path::new("/")).expect("list_directory");
    assert!(
        libraries
            .iter()
            .any(|l| l.path == Path::new(&format!("/{}", config.repo))),
        "復元した接続でライブラリ一覧が取れること: {:?}",
        libraries.iter().map(|l| &l.name).collect::<Vec<_>>()
    );
    eprintln!(
        "登録しました: seafile{}://{}@{}:{}/",
        if config.secure { "" } else { "http" },
        config.user,
        config.host,
        config.port
    );
}
