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
//! set NEXTFILER_WEBDAV_EXPECT_DIGEST=1     # 指定時は Digest への切替を必須とする（#961）
//! cargo test --lib webdav_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! 環境変数が未設定なら**テストは何も検証せずに成功で抜ける**（`--ignored` を付けて全体を
//! 流したときに、設定していない開発者の手元で失敗させないため）。書き込み系テストは
//! `NEXTFILER_WEBDAV_PATH` 配下に一時ディレクトリを作り、最後に削除する。
//!
//! # 検証済みのサーバー（最終確認 2026-07-23、#960 の 7 本目を含む）
//!
//! | サーバー | 構成 | 結果 |
//! |---|---|---|
//! | wsgidav 4.3.5 | 平文 HTTP（`webdav://localhost:8080/`） | 7/7 成功 |
//! | wsgidav 4.3.5 | HTTPS・自己署名（`davs://localhost:8443/`、証明書 TOFU 経路） | 7/7 成功 |
//! | Nextcloud 33.0.6 | 平文 HTTP・ベースパス `/remote.php/dav/files/alice/...` | 7/7 成功 |
//! | wsgidav 4.3.5 | 平文 HTTP・**Digest のみ**（`accept_basic: false`、ポート 8082） | 7/7 成功 |
//! | wsgidav 4.3.5 | HTTPS 自己署名・**Digest のみ**（ポート 8444、証明書 TOFU と併用） | 7/7 成功 |
//!
//! 作成日時（#1748）は 2026-08-18 に 2 台で実測した。`DAV:creationdate` を PROPFIND の要求に
//! 足しても一覧は壊れず、上表のライブ 9 本もそのまま通る。
//!
//! | サーバー | 結果 |
//! |---|---|
//! | wsgidav 4.3.5（平文 8080） | 10/10 が値を返し、**うち 2 件が更新日時と別の時刻**（後から更新日時だけ動かしたファイル） |
//! | Nextcloud 33（平文 8081・`/remote.php/dav/files/alice`） | ファイル 6 件は実日時。**コレクション 4 件は値に Unix エポックを返す** |
//!
//! **Nextcloud のエポックは番兵**で、コレクションの作成日時を持たないのに `creationdate` 自体は
//! 返してくる。そのまま採ると一覧のフォルダーが全行「1970/01/01」と表示されるため、
//! `parse_creation_date` が捨てて `None` にしている（修正後の実測は 6/10）。
//!
//! wsgidav の応答では、同じ `<response>` の中でコレクションの `getcontentlength` が 404 の
//! propstat で返っている＝「要求したが供給できないプロパティ」の経路もそこで実際に通っている。
//!
//! Digest の 2 行は「Basic を一切受け付けないサーバー」で、列挙・1 MiB のストリーミング往復・
//! サーバーサイド COPY/MOVE・衝突解決までを含めて通ることを確認したもの（#961）。
//! チャレンジは `Digest realm="/", nonce="...", algorithm=MD5, qop="auth"`。
//!
//! 5 構成とも、種別判定の `PROPFIND` を廃した後（#960）のコレクション COPY / MOVE / 改名 /
//! 再帰 DELETE が配下ごと正しく処理されることを確認している。wsgidav のアクセスログでは
//! `COPY` / `MOVE` / `DELETE` が先行 `PROPFIND` なしの単発リクエストとして届き、`Depth` を
//! 送っていないにもかかわらずサーバー側が `depth=infinity` と解釈していた。
//!
//! 実運用サーバー特有の点として、Nextcloud の**深いベースパス**（`/remote.php/dav/files/<user>`）
//! でも一覧・往復・衝突解決が通ることを確認した。パーセントエンコードの往復は、共有直下に
//! 意図的に置いた `plus+sign.txt`（`+`）・`special #hash & ampersand.txt`（`%23` / `%26`）・
//! `spaces in name`（`%20`）・`日本語フォルダー`（非 ASCII）で 3 サーバーとも検証している。

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
use crate::infrastructure::webdav_filesystem::client::WebDavClient;
use crate::infrastructure::webdav_filesystem::connections::WebDavConnections;
use crate::infrastructure::webdav_filesystem::repository::WebDavConnectionRepository;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// フルパスを `(親, 名前)` へ割って [`WritableFileSystem::create_dir`] を呼ぶ（#1855）。
///
/// WebDAV はパスベースなので、テストが「作りたい場所」をフルパスで書けるほうが読みやすい。
/// 割るのはここ 1 か所。
fn mkdir(writable: &dyn WritableFileSystem, path: &Path) -> Result<PathBuf, AppError> {
    let parent = path.parent().expect("親を持つパス");
    let name = path.file_name().expect("名前を持つパス").to_string_lossy();
    writable.create_dir(parent, &name, None)
}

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
        // 捕捉した指紋を出力する。サーバー側で控えている値（`openssl x509 -fingerprint
        // -sha256` 等）と突き合わせて、実装の算出結果が正しいことを目視確認するため。
        // 本実装の表記は `SHA256:` + 大文字 16 進（コロン無し）。
        eprintln!(
            "captured server certificate: {} (status: {:?})",
            captured.fingerprint, captured.status
        );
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

/// 作成日時（#1748）を実サーバーの PROPFIND から取れること。
///
/// **`DAV:creationdate` は RFC 4918 の任意プロパティ**なので、対応しているサーバーでは値が
/// 入り、対応していないサーバーでは `None` になる（どちらも正常）。ここで確かめたいのは
/// **要求に足したせいで一覧そのものが壊れないこと**——サイズ・更新日時・種別が従来どおり
/// 取れることを併せて見る。値が入ったときは更新日時と別々に解決されていることも見る。
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_list_reports_creation_date_without_breaking_the_listing() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    assert!(!items.is_empty(), "一覧が空になっていないこと");

    let mut with_created = 0usize;
    let mut differing = 0usize;
    for item in &items {
        eprintln!(
            "  {} {} created={:?} modified={:?}",
            if item.is_dir() { "[D]" } else { "[F]" },
            item.name,
            item.created,
            item.last_modified
        );
        if item.created.is_some() {
            with_created += 1;
            if item.created != item.last_modified {
                differing += 1;
            }
        }
    }

    // 更新日時は creationdate を足す前から取れていた。ここが空になっていたら、要求を
    // 増やしたせいで応答の解釈が壊れている。
    assert!(
        items.iter().any(|i| i.last_modified.is_some()),
        "更新日時は従来どおり取れているべき"
    );
    eprintln!(
        "creationdate: {}/{} items carry a value ({} differ from last_modified)",
        with_created,
        items.len(),
        differing
    );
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
    // panic 経路でもサーバー上に残さない（末尾の明示削除はガードに委ねる）。
    let _guard = WorkDirGuard::create(&fs, work_path.clone());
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
    mkdir(writable, &copy_dir).expect("MKCOL copy dir");
    let delegate = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&delegate, false);
    writable
        .copy_items(
            std::slice::from_ref(&file_path),
            None,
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

    // 後片付けは `WorkDirGuard` の Drop が行う（コレクションの再帰 DELETE）。
    // 削除そのものの確認はここで明示的に 1 度だけ行う。
    writable
        .delete_items(std::slice::from_ref(&work_path), None, None, None, None)
        .expect("DELETE work dir");
    assert!(!fs.exists(&work_path), "削除後は存在しないこと");
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_collection_copy_move_keeps_children() {
    // コレクションの COPY / MOVE で**配下が付いてくる**ことを実サーバーで確かめる（#960）。
    //
    // 対象がコレクションかを事前に調べるのをやめ、`Depth` を送らずに RFC 4918 §9.8.3 /
    // §9.9.2 の既定（infinity）へ委ねている。ここが `Depth: 0` へ退行すると、**サーバーは
    // 201 を返すのに中身が空のディレクトリができる**という静かな取りこぼしになる。
    // モックでは「送ったヘッダー」しか見られないので、実サーバーでしか捕まらない。
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    let work = format!(
        "{}/nextfiler-tree-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    // work/tree/leaf.txt と、コピー・移動の受け皿を用意する。
    let tree = PathBuf::from(format!("{work}/tree"));
    mkdir(writable, &tree).expect("MKCOL tree");
    let leaf = PathBuf::from(format!("{work}/tree/leaf.txt"));
    {
        let payload = b"leaf";
        let mut writer = writable
            .open_write(&leaf, Some(payload.len() as u64), None, None)
            .expect("open_write leaf");
        writer.write_all(payload).expect("write leaf");
        writer.flush().expect("flush leaf");
    }
    let copy_dest = PathBuf::from(format!("{work}/copy-dest"));
    mkdir(writable, &copy_dest).expect("MKCOL copy-dest");
    let move_dest = PathBuf::from(format!("{work}/move-dest"));
    mkdir(writable, &move_dest).expect("MKCOL move-dest");

    let delegate = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&delegate, false);

    // COPY: 配下ごと複製されること（コピー元も残ること）。
    writable
        .copy_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &copy_dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side COPY of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!("{work}/copy-dest/tree/leaf.txt"))),
        "コレクションの COPY は配下ごと複製されること（Depth の取りこぼし検出）"
    );
    assert!(fs.exists(&leaf), "COPY 後もコピー元の配下が残ること");

    // MOVE: 配下ごと移り、元が消えること。
    writable
        .move_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &move_dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("server-side MOVE of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!("{work}/move-dest/tree/leaf.txt"))),
        "コレクションの MOVE は配下ごと移ること"
    );
    assert!(!fs.exists(&tree), "MOVE 後は移動元が消えていること");

    // 改名（コレクション相手の MOVE）。
    let moved = PathBuf::from(format!("{work}/move-dest/tree"));
    writable
        .rename(&moved, "renamed-tree", None)
        .expect("MOVE rename of a collection");
    assert!(
        fs.exists(&PathBuf::from(format!(
            "{work}/move-dest/renamed-tree/leaf.txt"
        ))),
        "改名後も配下が付いてくること"
    );

    // 削除（コレクションの再帰 DELETE）。
    writable
        .delete_items(std::slice::from_ref(&move_dest), None, None, None, None)
        .expect("DELETE collection");
    assert!(!fs.exists(&move_dest), "削除後は存在しないこと");
}

/// 指定した選択を返すだけの `JobUiDelegate`（衝突解決の分岐を実サーバーで確かめるため）。
struct StubUi(crate::domain::job_ui::OverwriteChoice);

impl crate::domain::job_ui::JobUiDelegate for StubUi {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> crate::domain::job_ui::OverwriteChoice {
        self.0
    }
}

/// 作業ディレクトリをテスト終了時に必ず片付ける RAII ガード。
///
/// 各テストは末尾で明示的に削除するが、途中の `assert!` が落ちるとそこで巻き戻るため、
/// 実サーバー上に `nextfiler-*` が残る。ライブテストは同じサーバーへ繰り返し流すので、
/// 失敗のたびに残骸が積み上がってしまう。`Drop` なら panic 経路でも片付く。
///
/// 後始末なので失敗は伝播させず警告ログに留める（テスト結果を後始末の失敗で塗り替えない）。
struct WorkDirGuard {
    fs: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl WorkDirGuard {
    /// 作業ディレクトリを作成し、片付けを予約したガードを返す。
    fn create(fs: &Arc<dyn FileSystem>, path: PathBuf) -> Self {
        mkdir(fs.as_writable().expect("webdav is writable"), &path)
            .unwrap_or_else(|e| panic!("MKCOL {}: {e}", path.display()));
        Self {
            fs: fs.clone(),
            path,
        }
    }
}

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable()
            && let Err(e) = w.delete_items(std::slice::from_ref(&self.path), None, None, None, None)
        {
            log::warn!(
                "failed to clean up live test dir {}: {e}",
                self.path.display()
            );
            eprintln!("  (cleanup failed for {}: {e})", self.path.display());
        }
    }
}

/// ファイル全体を読み出す小さなヘルパー。
fn read_all(fs: &dyn FileSystem, path: &Path) -> Vec<u8> {
    let mut buf = Vec::new();
    fs.open_read(path)
        .unwrap_or_else(|e| panic!("open_read {}: {e}", path.display()))
        .read_to_end(&mut buf)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    buf
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_existing_entries_are_addressable() {
    // 一覧に出た項目を実際に「引ける」ことを確かめる。パーセントエンコードの往復
    // （`encode_path` → サーバー → `href_to_server_path`）が壊れていると、一覧は出るのに
    // stat / ダウンロード / 列挙が 404 になる、という形で表面化する。
    //
    // 対象はサーバー上の実データをそのまま使う（名前をハードコードしない）。空白・多バイト・
    // `+` や `#`・`&` を含む名前が置かれていれば、それらが自動的に検証対象になる。
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };

    let items = collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");
    assert!(
        !items.is_empty(),
        "検証対象が無い（サーバーに何か置いてください）"
    );

    for item in &items {
        // 他のライブテストが作る一時作業ディレクトリ（`nextfiler-live-*` /
        // `nextfiler-conflict-*`）は対象外。既定では同一プロセス内で並行実行されるため、
        // 列挙した直後に相手のテストが削除してしまい 404 で落ちる（フレーク）ことがある。
        if item.name.starts_with("nextfiler-") {
            continue;
        }
        if item.is_dir() {
            // 空白・多バイトを含むディレクトリ名でも PROPFIND できること。
            let children = collect_directory(fs.as_ref(), &item.path)
                .unwrap_or_else(|e| panic!("list dir {:?}: {e}", item.name));
            eprintln!("  [D] {} -> {} children", item.name, children.len());
        } else {
            // stat とダウンロードが一致すること（`+` や `#` を含む名前が壊れていないか）。
            let stat = fs
                .get_item(&item.path)
                .unwrap_or_else(|e| panic!("stat file {:?}: {e}", item.name));
            assert_eq!(
                stat.size, item.size,
                "{:?}: 一覧と stat でサイズが食い違う",
                item.name
            );
            let body = read_all(fs.as_ref(), &item.path);
            assert_eq!(
                body.len() as u64,
                item.size,
                "{:?}: ダウンロードしたバイト数がサイズと一致しない",
                item.name
            );
            eprintln!("  [F] {} -> {} bytes OK", item.name, body.len());
        }
    }
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_copy_conflict_respects_skip_and_overwrite() {
    // サーバーサイド COPY の衝突解決を実サーバーで確かめる。`supports_native_transfer = true`
    // のため、この経路が同一サーバー内コピーの主経路になる（共通層のストリーミングは通らない）。
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    let work = format!(
        "{}/nextfiler-conflict-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    // src/a.txt = "SOURCE"、dst/a.txt = "ORIGINAL"（衝突を作る）。
    let src_dir = PathBuf::from(format!("{work}/src"));
    let dst_dir = PathBuf::from(format!("{work}/dst"));
    mkdir(writable, &src_dir).expect("MKCOL src");
    mkdir(writable, &dst_dir).expect("MKCOL dst");

    let put = |path: &Path, body: &[u8]| {
        let mut w = writable
            .open_write(path, Some(body.len() as u64), None, None)
            .expect("open_write");
        w.write_all(body).expect("write");
        w.flush().expect("flush");
    };
    let src_file = PathBuf::from(format!("{work}/src/a.txt"));
    let dst_file = PathBuf::from(format!("{work}/dst/a.txt"));
    put(&src_file, b"SOURCE");
    put(&dst_file, b"ORIGINAL");

    // Skip: 宛先は元のままでなければならない（無確認上書きの回帰防止）。
    {
        let ui = StubUi(OverwriteChoice::Skip);
        let mut conflict = ConflictResolver::new(&ui, false);
        writable
            .copy_items(
                std::slice::from_ref(&src_file),
                None,
                None,
                &dst_dir,
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("copy_items (skip) should not error");
        assert_eq!(
            read_all(fs.as_ref(), &dst_file),
            b"ORIGINAL".to_vec(),
            "Skip を選んだのに宛先が上書きされている"
        );
    }

    // Overwrite: 宛先が置き換わること（Overwrite: T がサーバーに受理されること）。
    {
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        writable
            .copy_items(
                std::slice::from_ref(&src_file),
                None,
                None,
                &dst_dir,
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("copy_items (overwrite)");
        assert_eq!(
            read_all(fs.as_ref(), &dst_file),
            b"SOURCE".to_vec(),
            "Overwrite を選んだのに宛先が置き換わっていない"
        );
    }

    // 後片付けは `WorkDirGuard` の Drop に任せる。
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_large_file_streaming_and_progress() {
    // 大きめのファイルで「メモリに載せきらないストリーミング」と「進捗通知」を確認する。
    // 小さいファイルの往復だけでは、チャンク境界での進捗累積やサーバー側の
    // `Content-Length` 受理といった、実運用で効く部分が検証できない。
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");

    // --- 1) 既存の大きめファイル（binary/sample-1mb.bin 等）をダウンロードする ---
    let binary_dir = PathBuf::from(format!("{}/binary", base.trim_end_matches('/')));
    if let Ok(children) = collect_directory(fs.as_ref(), &binary_dir) {
        for child in children.iter().filter(|c| !c.is_dir()) {
            let body = read_all(fs.as_ref(), &child.path);
            assert_eq!(
                body.len() as u64,
                child.size,
                "{:?}: ストリーミングダウンロードのバイト数が一覧のサイズと一致しない",
                child.name
            );
            eprintln!(
                "  downloaded {} -> {} bytes (streamed)",
                child.name,
                body.len()
            );
        }
    }

    // --- 2) 1 MB を進捗コールバック付きでアップロードする ---
    let work = PathBuf::from(format!(
        "{}/nextfiler-stream-{}",
        base.trim_end_matches('/'),
        std::process::id()
    ));
    let _guard = WorkDirGuard::create(&fs, work.clone());

    const CHUNK: usize = 64 * 1024;
    const CHUNKS: usize = 16; // 合計 1 MiB
    let total = (CHUNK * CHUNKS) as u64;
    let payload: Vec<u8> = (0..CHUNK * CHUNKS).map(|i| (i % 251) as u8).collect();

    let seen = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
    let sink = seen.clone();
    let target = work.join("sample-upload.bin");
    {
        let mut w = writable
            .open_write(
                &target,
                Some(total),
                Some(Arc::new(move |n: u64| sink.lock().unwrap().push(n))),
                None,
            )
            .expect("open_write");
        // 実際の転送層と同じくチャンクに分けて書く（進捗が刻まれることを見るため）。
        for chunk in payload.chunks(CHUNK) {
            w.write_all(chunk).expect("write chunk");
        }
        w.flush().expect("flush commits the upload");
    }

    let progress = seen.lock().unwrap().clone();
    eprintln!(
        "  upload progress ticks: {} (first={:?}, last={:?})",
        progress.len(),
        progress.first(),
        progress.last()
    );
    assert!(
        progress.len() >= 2,
        "チャンクごとに進捗が通知されるべき: {progress:?}"
    );
    assert!(
        progress.windows(2).all(|w| w[0] < w[1]),
        "進捗は単調増加すべき: {progress:?}"
    );
    assert_eq!(
        progress.last().copied(),
        Some(total),
        "最終進捗が総バイト数と一致すべき"
    );

    // --- 3) 往復して内容が壊れていないことを確認する ---
    let stat = fs.get_item(&target).expect("stat uploaded file");
    assert_eq!(stat.size, total, "サーバー側のサイズが一致すること");
    let downloaded = read_all(fs.as_ref(), &target);
    assert_eq!(downloaded.len() as u64, total, "ダウンロードのバイト数");
    assert_eq!(downloaded, payload, "内容が一致すること（バイナリ安全性）");

    // 後片付けは `WorkDirGuard` の Drop に任せる。
}

#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_digest_authentication_is_negotiated() {
    // Digest（#961）は**サーバーの提示に従って自動選択される**ため、上の各テストは
    // Basic のサーバーでも Digest のサーバーでもそのまま通ってしまう。つまり
    // 「Digest を要求するサーバーへ繋がること」は上の結果だけでは分からない。
    // ここでは学習結果そのものを見て、どちらが選ばれたかを表に出す。
    //
    // Basic を受け付けるサーバーで Digest へ切り替わらないのは**正しい**挙動なので、
    // 既定では選ばれた方式を報告するだけにする。Digest 専用サーバーへ向けたときは
    // `NEXTFILER_WEBDAV_EXPECT_DIGEST=1` を付けて、切り替わったことを失敗で守る。
    let Some(cfg) = live_config() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let Some(Credential::UsernamePassword { password, .. }) = cfg.credential.clone() else {
        eprintln!("NEXTFILER_WEBDAV_USER/PASS not set; skipping digest test");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let trusted = Arc::new(TrustedCertsStore::with_path(
        dir.path().join("webdav_trusted_certs.json"),
    ));
    let build = |user: &str, password: Option<&str>, mode: CertMode| {
        WebDavClient::new(
            &cfg.host,
            cfg.port,
            cfg.secure,
            user,
            password,
            trusted.clone(),
            Duration::from_secs(20),
            Duration::from_secs(30),
            mode,
        )
        .expect("client builds without network access")
    };

    // HTTPS なら TOFU で受理してから本接続する（`connect()` と同じ手順）。
    if cfg.secure {
        let probe = build("", None, CertMode::CaptureOnly);
        block_on_async(probe.probe_handshake())
            .expect("probe runtime")
            .expect("probe handshake");
        let captured = probe.captured_cert().expect("captured certificate");
        trusted
            .insert(&cfg.host, cfg.port, &captured.fingerprint)
            .expect("trust server certificate");
    }

    let client = build(&cfg.user, Some(&password), CertMode::Strict);
    // 資格情報が通ること自体は Basic でも Digest でも同じように成功する。
    block_on_async(client.validate_access(&cfg.base_path))
        .expect("validate runtime")
        .expect("PROPFIND with the configured credentials");
    let negotiated_digest = client.uses_digest();
    eprintln!(
        "negotiated authentication scheme against {}: {}",
        cfg.host,
        if negotiated_digest { "Digest" } else { "Basic" }
    );
    if std::env::var("NEXTFILER_WEBDAV_EXPECT_DIGEST").is_ok() {
        assert!(
            negotiated_digest,
            "Digest を要求するサーバーのはずが 401 + WWW-Authenticate: Digest を受けていない"
        );
    } else if !negotiated_digest {
        eprintln!("server accepts Basic; set NEXTFILER_WEBDAV_EXPECT_DIGEST=1 to require Digest");
        return;
    }

    // 転送前の nonce 取り直しが実サーバーで害を出さないこと（`OPTIONS` を投げるだけなので
    // 対象が存在しなくてもよい）。この後の PUT/GET が通るかは他のライブテストが見ている。
    let url = client.url_for(&format!("{}/nonexistent.bin", cfg.base_path), false);
    block_on_async(client.refresh_auth_for_transfer(&url)).expect("refresh runtime");
    assert!(
        client.uses_digest(),
        "取り直しの後も Digest のままであるべき"
    );
}

/// #1035: Office 直リンク（`document_url`）の出し分けが、実サーバー相手でも実機で確かめた
/// 判定表どおりになることを確かめる。
///
/// HTTPS では「証明書を Windows の証明書ストアで検証できるか」がハンドシェイク中に決まり、
/// そこへ「資格情報が要るか」（Office は認証を試みない）が重なる。期待値は環境変数で宣言する
/// （省略時は報告のみ。任意のサーバーへ向けても落ちないようにするため）:
///
/// - `NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=1` — 直リンクを出すはず（HTTPS なら検証できる証明書
///   ＋匿名、平文なら匿名）
/// - `NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=0` — ブラウザーへ倒すはず（TOFU でだけ受理した証明書、
///   または資格情報が要るサーバー）
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_platform_trust_gates_the_office_direct_link() {
    let Some(cfg) = live_config() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let Some((_d, fs, base)) = connect() else {
        return;
    };

    // 実行より先に列挙が走る（＝判定材料はハンドシェイクで揃っている）という前提そのものを
    // 再現する。ここを飛ばすと未ハンドシェイクで必ず伏せる側に落ちる。
    collect_directory(fs.as_ref(), Path::new(&base)).expect("list base path");

    let web = fs
        .as_web_openable()
        .expect("webdav exposes the web-open capability");
    let sample = PathBuf::from(format!("{}/Book 1.xlsx", base.trim_end_matches('/')));
    let document = web.document_url(&sample);
    eprintln!(
        "document_url over {}://{}:{} ({}) => {:?}",
        if cfg.secure { "davs" } else { "webdav" },
        cfg.host,
        cfg.port,
        if cfg.credential.is_some() {
            "authenticated"
        } else {
            "anonymous"
        },
        document
    );
    assert!(
        web.browser_url(&sample).is_ok(),
        "ブラウザー経路は接続の形に関わらず残る（無反応にしない）"
    );

    match std::env::var("NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK").as_deref() {
        Ok("1") => assert!(
            document.is_ok(),
            "Office が開けると実機で確かめた構成では直リンクを出すべき"
        ),
        Ok("0") => assert!(
            document.is_err(),
            "Office が開けない構成で直リンクを出すと、空の Office が起動して終わる"
        ),
        _ => {
            eprintln!("set NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK=1/0 to assert the expected verdict")
        }
    }
}

/// #2627: 実サーバーで `create_file` が既存の中身を変えない（`If-None-Match: *` → 412）こと。
#[test]
#[ignore = "requires a real WebDAV server via NEXTFILER_WEBDAV_* environment variables"]
fn live_exclusive_create_keeps_existing_content() {
    let Some((_d, fs, base)) = connect() else {
        eprintln!("NEXTFILER_WEBDAV_HOST not set; skipping live WebDAV test");
        return;
    };
    let writable = fs.as_writable().expect("webdav is writable");
    let work = format!(
        "{}/nextfiler-2627-{}",
        base.trim_end_matches('/'),
        std::process::id()
    );
    let work_path = PathBuf::from(&work);
    // panic 経路でもサーバー上に残さない（作業コレクションごと消える）。
    let _guard = WorkDirGuard::create(&fs, work_path.clone());

    let existing = work_path.join("exists.txt");
    {
        let mut writer = writable
            .open_write(&existing, Some(8), None, None)
            .expect("open_write");
        writer.write_all(b"original").expect("write");
        writer.flush().expect("flush");
    }

    let result = writable.create_file(&work_path, "exists.txt", None);
    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(read_all(&*fs, &existing), b"original");

    let created = writable
        .create_file(&work_path, "fresh.txt", None)
        .expect("a new name must be created");
    assert!(fs.exists(&created));
}
