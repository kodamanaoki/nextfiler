//! 実 WebDAV サーバーに対するライブ検証（#870、`#[ignore]`・CI 非対象）。
//!
//! [`WebDavConnections`] ホルダー経由の end-to-end フロー（プロファイル/資格情報登録 →
//! 遅延接続 → 列挙 → 作成 → アップロード → ダウンロード → サーバーサイド COPY/MOVE → 削除）を
//! 検証する。
//!
//! # FTP のライブテストと異なり接続先を環境変数で与える
//!
//! FTP（#871）は公開テストサーバー `test.rebex.net` を直接指しているが、WebDAV には同等に
//! 安定した読み書き可能な公開サーバーが無い（読み取り専用・停止済み・要サインアップの
//! いずれか）。第三者サーバーの可用性にテストを縛らないため、接続先は環境変数で与える:
//!
//! ```text
//! set NEXTFILER_WEBDAV_HOST=cloud.example.com
//! set NEXTFILER_WEBDAV_PORT=443            # 省略可（既定 443 / 平文なら 80）
//! set NEXTFILER_WEBDAV_PATH=/remote.php/dav/files/alice   # 省略可（既定 /）
//! set NEXTFILER_WEBDAV_USER=alice          # 省略時は認証なしで接続
//! set NEXTFILER_WEBDAV_PASS=app-password
//! set NEXTFILER_WEBDAV_PLAIN=1             # 指定時は webdav://（平文 HTTP）
//! cargo test --lib webdav_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! 環境変数が未設定なら**テストは何も検証せずに成功で抜ける**（`--ignored` を付けて全体を
//! 流したときに、設定していない開発者の手元で失敗させないため）。書き込み系テストは
//! `NEXTFILER_WEBDAV_PATH` 配下に一時ディレクトリを作り、最後に削除する。

use crate::domain::credential::Credential;
use crate::domain::file_system::{FileSystem, collect_directory};
use crate::infrastructure::cert_tofu::TrustedCertsStore;
use crate::infrastructure::webdav_filesystem::connections::WebDavConnections;
use crate::infrastructure::webdav_filesystem::repository::WebDavConnectionRepository;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 環境変数から読んだ接続設定。
struct LiveConfig {
    host: String,
    port: u16,
    base_path: String,
    user: String,
    credential: Option<Credential>,
    secure: bool,
}

/// 環境変数を読む。`NEXTFILER_WEBDAV_HOST` が未設定なら `None`（テストはスキップ扱い）。
fn live_config() -> Option<LiveConfig> {
    let host = std::env::var("NEXTFILER_WEBDAV_HOST").ok()?;
    if host.trim().is_empty() {
        return None;
    }
    let secure = std::env::var("NEXTFILER_WEBDAV_PLAIN").is_err();
    let port = std::env::var("NEXTFILER_WEBDAV_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(if secure { 443 } else { 80 });
    let base_path = std::env::var("NEXTFILER_WEBDAV_PATH").unwrap_or_else(|_| "/".to_string());
    let user = std::env::var("NEXTFILER_WEBDAV_USER").unwrap_or_default();
    let credential = if user.is_empty() {
        None
    } else {
        Some(Credential::UsernamePassword {
            username: user.clone(),
            domain: None,
            password: std::env::var("NEXTFILER_WEBDAV_PASS").unwrap_or_default(),
        })
    };
    Some(LiveConfig {
        host,
        port,
        base_path,
        user,
        credential,
        secure,
    })
}

/// 一時パスのホルダー（実データディレクトリを汚さない）。
fn temp_holder() -> (tempfile::TempDir, WebDavConnections) {
    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("webdav_trusted_certs.json"),
    ));
    let repo = WebDavConnectionRepository::with_profile_path(dir.path().join("webdav.json"));
    (dir, WebDavConnections::with_parts(trusted, repo))
}

/// 設定を読み、TOFU 受理（HTTPS のみ）まで済ませた FS を返す。未設定なら `None`。
fn connect() -> Option<(tempfile::TempDir, Arc<dyn FileSystem>, String)> {
    let cfg = live_config()?;
    let (dir, holder) = temp_holder();

    // HTTPS は初回接続なので TOFU プローブ結果を無条件に信頼登録する（ライブ検証用途）。
    if cfg.secure {
        let captured = holder
            .probe_cert(&cfg.host, cfg.port)
            .expect("probe server certificate");
        holder
            .trust_cert(&cfg.host, cfg.port, &captured.fingerprint)
            .expect("trust server certificate");
    }

    let fs = holder
        .register(
            &cfg.host,
            cfg.port,
            &cfg.user,
            cfg.secure,
            cfg.credential,
            false,
        )
        .expect("register webdav endpoint");
    Some((dir, fs, cfg.base_path))
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_list_base_path() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    eprintln!("listed {} items under {base}", items.len());
    for item in items.iter().take(20) {
        eprintln!(
            "  {} {} ({} bytes)",
            if item.is_dir() { "[D]" } else { "[F]" },
            item.name,
            item.size
        );
    }
    // 一覧はフォルダー優先＋名前順に整列している。
    let dirs_then_files: Vec<bool> = items.iter().map(|i| i.is_dir()).collect();
    let first_file = dirs_then_files.iter().position(|d| !d);
    if let Some(idx) = first_file {
        assert!(
            dirs_then_files[idx..].iter().all(|d| !d),
            "フォルダー優先で整列されているべき"
        );
    }
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_roundtrip_create_upload_copy_move_delete() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    // 衝突しない作業ディレクトリを作る（プロセス ID を混ぜる）。
    let work = format!(
        "{}/nextfiler-live-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    writable
        .create_dir(&work_path, None)
        .expect("MKCOL work dir");
    assert!(fs.exists(&work_path), "作成したコレクションが存在すること");

    // アップロード（PUT のストリーミング経路）。
    let payload = b"nextfiler webdav live test payload";
    let file_path = PathBuf::from(format!("{work}/hello.txt"));
    {
        let mut writer = writable
            .open_write(&file_path, Some(payload.len() as u64), None, None)
            .expect("open_write");
        writer.write_all(payload).expect("write payload");
        // flush でサーバー応答を検査する（ここでエラーが表面化する契約）。
        writer.flush().expect("flush commits the upload");
    }

    // メタデータが取れること。
    let item = fs.get_item(&file_path).expect("stat uploaded file");
    assert_eq!(item.size, payload.len() as u64, "サイズが一致すること");
    assert!(!item.is_dir());

    // ダウンロードして内容一致を確認する。
    let mut buf = Vec::new();
    fs.open_read(&file_path)
        .expect("open_read")
        .read_to_end(&mut buf)
        .expect("read body");
    assert_eq!(buf, payload, "アップロードした内容と一致すること");

    // サーバーサイド COPY（supports_native_transfer = true の経路）。
    assert!(
        writable.supports_native_transfer(),
        "WebDAV はサーバーサイド COPY/MOVE を持つ"
    );
    let copy_dir = PathBuf::from(format!("{work}/copied"));
    writable
        .create_dir(&copy_dir, None)
        .expect("MKCOL copy dir");
    let delegate = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&delegate, false);
    writable
        .copy_items(
            std::slice::from_ref(&file_path),
            None,
            &copy_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side COPY");
    let copied = PathBuf::from(format!("{work}/copied/hello.txt"));
    assert!(fs.exists(&copied), "COPY 後にコピー先が存在すること");
    assert!(fs.exists(&file_path), "COPY 後もコピー元が残ること");

    // 改名（MOVE の同一ディレクトリ内利用）。
    writable
        .rename(&file_path, "renamed.txt", None)
        .expect("MOVE rename");
    let renamed = PathBuf::from(format!("{work}/renamed.txt"));
    assert!(fs.exists(&renamed), "改名後の名前で存在すること");
    assert!(!fs.exists(&file_path), "旧名は消えていること");

    // 後片付け: 作業ディレクトリごと再帰削除（DELETE on collection）。
    writable
        .delete_items(std::slice::from_ref(&work_path), None, None, None, None)
        .expect("DELETE work dir");
    assert!(!fs.exists(&work_path), "削除後は存在しないこと");
}
