//! 実 S3 / S3 互換サーバーに対するライブ検証（#407、`#[ignore]`・CI 非対象）。
//!
//! モックサーバー（mockito）は**こちらが決めた応答**しか返さないため、署名が実サーバーに
//! 受け入れられるか・XML の実物を解釈できるか・フォルダーの写像が実際のキー空間で成立するかは
//! 分からない。ここは本物のサーバーに対して end-to-end で確かめる。
//!
//! # 接続先は環境変数で与える
//!
//! WebDAV（#870）と同じ方針。読み書きできる公開 S3 は無い（AWS はアカウントと課金が要る）ため、
//! ローカルの MinIO などを指す:
//!
//! ```text
//! set NEXTFILER_S3_HOST=127.0.0.1
//! set NEXTFILER_S3_PORT=9000
//! set NEXTFILER_S3_PLAIN=1                 # 指定時は s3http://（平文 HTTP）
//! set NEXTFILER_S3_KEY=nextfiler
//! set NEXTFILER_S3_SECRET=nextfiler-407
//! set NEXTFILER_S3_REGION=us-east-1        # 省略可（既定 us-east-1）
//! set NEXTFILER_S3_BUCKET=nextfiler-test   # 書き込み先バケット
//! cargo test --lib s3_filesystem::live_server_test -- --ignored --nocapture
//! ```
//!
//! 環境変数が未設定なら**テストは何も検証せずに成功で抜ける**（`--ignored` を付けて全体を
//! 流したときに、設定していない開発者の手元で失敗させないため）。書き込み系は
//! `nextfiler-live-<pid>/` 配下だけを触り、最後に消す。
//!
//! # 検証済みのサーバー
//!
//! | サーバー | 構成 | 結果 |
//! |---|---|---|
//! | MinIO（`quay.io/minio/minio:latest`） | 平文 HTTP・path-style（`s3http://127.0.0.1:9000`） | 下記テストすべて成功（2026-08-08） |

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::s3_filesystem::client::{S3Client, S3Endpoint};
use crate::infrastructure::s3_filesystem::connections::S3Connections;
use crate::infrastructure::s3_filesystem::filesystem::S3FileSystem;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 環境変数から読んだ接続設定。
struct LiveConfig {
    host: String,
    port: u16,
    secure: bool,
    access_key_id: String,
    secret_access_key: String,
    region: String,
    bucket: String,
}

impl LiveConfig {
    /// 環境変数から読む。必須項目が欠けていれば `None`（テストはスキップ）。
    fn from_env() -> Option<Self> {
        let host = std::env::var("NEXTFILER_S3_HOST").ok()?;
        let access_key_id = std::env::var("NEXTFILER_S3_KEY").ok()?;
        let secret_access_key = std::env::var("NEXTFILER_S3_SECRET").ok()?;
        let bucket = std::env::var("NEXTFILER_S3_BUCKET").ok()?;
        let secure = std::env::var("NEXTFILER_S3_PLAIN").is_err();
        let port = std::env::var("NEXTFILER_S3_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| S3Endpoint::default_port(secure));
        let region =
            std::env::var("NEXTFILER_S3_REGION").unwrap_or_else(|_| "us-east-1".to_string());
        Some(Self {
            host,
            port,
            secure,
            access_key_id,
            secret_access_key,
            region,
            bucket,
        })
    }

    fn credential(&self) -> Credential {
        Credential::AccessKey {
            access_key_id: self.access_key_id.clone(),
            secret_access_key: self.secret_access_key.clone(),
            region: self.region.clone(),
        }
    }

    fn filesystem(&self) -> S3FileSystem {
        let endpoint = S3Endpoint {
            host: self.host.clone(),
            port: self.port,
            secure: self.secure,
            path_style: S3Endpoint::default_path_style(&self.host),
        };
        let client = S3Client::new(
            endpoint,
            SigningCredentials {
                access_key_id: self.access_key_id.clone(),
                secret_access_key: self.secret_access_key.clone(),
                region: self.region.clone(),
            },
        )
        .expect("failed to build the S3 client");
        S3FileSystem::new(Arc::new(client), format!("{}:{}", self.host, self.port))
    }

    /// このテスト実行専用の作業フォルダー（`/バケット/nextfiler-live-<pid>`）。
    fn work_dir(&self) -> PathBuf {
        PathBuf::from(format!(
            "/{}/nextfiler-live-{}",
            self.bucket,
            std::process::id()
        ))
    }
}

/// 環境変数が無ければ `None` を返し、呼び出し側がスキップする。
macro_rules! live_or_skip {
    () => {
        match LiveConfig::from_env() {
            Some(config) => config,
            None => {
                eprintln!("NEXTFILER_S3_* が未設定のためスキップします");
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

/// フルパスを `(親, 名前)` へ割って [`WritableFileSystem::create_dir`] を呼ぶ（#1855）。
///
/// S3 はパスベースなので、テストが「作りたい場所」をフルパスで書けるほうが読みやすい。割るのは
/// ここ 1 か所で、`/should-not-be-created` のようなルート直下も親 `/` として渡る（拒否の検査が
/// 成立する）。
fn mkdir(writable: &dyn WritableFileSystem, path: &Path) -> Result<PathBuf, AppError> {
    let parent = path.parent().expect("親を持つパス");
    let name = path.file_name().expect("名前を持つパス").to_string_lossy();
    writable.create_dir(parent, &name, None)
}

fn write_file(fs: &S3FileSystem, path: &Path, body: &[u8]) {
    let writable = fs.as_writable().expect("S3 is writable");
    let mut writer = writable
        .open_write(path, Some(body.len() as u64), None, None)
        .expect("open_write");
    writer.write_all(body).expect("write_all");
    writer.flush().expect("flush");
}

fn read_file(fs: &S3FileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn names(fs: &S3FileSystem, dir: &Path) -> Vec<String> {
    collect_directory(fs, dir)
        .expect("list_directory")
        .into_iter()
        .map(|i| i.name)
        .collect()
}

/// 作業フォルダーを丸ごと消す（後始末）。
fn cleanup(fs: &S3FileSystem, work: &Path) {
    if let Some(writable) = fs.as_writable() {
        let _ = writable.delete_items(&[work.to_path_buf()], None, None, None, None);
    }
}

// ─── 読み取り ────────────────────────────────────────────────────────

/// バケット一覧（ルート）が取れること。**署名が実サーバーに受理される**ことの最初の関門。
#[test]
#[ignore]
fn live_lists_buckets_at_the_root() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let buckets = names(&fs, Path::new("/"));
    assert!(
        buckets.contains(&config.bucket),
        "書き込み先バケットが一覧に出ること: {buckets:?}"
    );
}

/// `CommonPrefixes` がフォルダーとして、`Contents` がファイルとして見えること。
#[test]
#[ignore]
fn live_lists_a_bucket_as_a_hierarchy() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let items =
        collect_directory(&fs, Path::new(&format!("/{}", config.bucket))).expect("list_directory");
    // フォルダーが先、次にファイル（クライアント側で整えた順序）。
    let first_file = items.iter().position(|i| !i.is_dir());
    if let Some(pos) = first_file {
        assert!(
            items[pos..].iter().all(|i| !i.is_dir()),
            "フォルダーが先に並ぶこと: {:?}",
            items
                .iter()
                .map(|i| (&i.name, i.is_dir()))
                .collect::<Vec<_>>()
        );
    }
}

// ─── 書き込み・往復 ──────────────────────────────────────────────────

/// 作成 → アップロード → ダウンロード → 削除の一巡。
#[test]
#[ignore]
fn live_round_trip_upload_and_download() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");

    mkdir(writable, &work).expect("create_dir");
    // フォルダーとして解決できること（マーカー経由）。
    assert!(fs.get_item(&work).expect("get_item").is_dir());

    let file = work.join("hello.txt");
    write_file(&fs, &file, b"live round trip");
    assert_eq!(read_file(&fs, &file), b"live round trip");
    assert_eq!(fs.get_item(&file).expect("get_item").size, 15);

    // 一覧に出ること（マーカーは中身として出ない）。
    let listed = names(&fs, &work);
    assert_eq!(listed, vec!["hello.txt"], "マーカーが混ざらないこと");

    cleanup(&fs, &work);
    assert!(!fs.exists(&file), "削除後は存在しない");
}

/// **0 バイトのファイルでも実体が作られること**（#1080 と同型の無音失敗を防ぐ）。
#[test]
#[ignore]
fn live_zero_byte_file_is_created() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let empty = work.join("empty.bin");
    write_file(&fs, &empty, b"");
    assert!(fs.exists(&empty), "0 バイトでも実体が作られること");
    assert_eq!(fs.get_item(&empty).expect("get_item").size, 0);
    assert_eq!(read_file(&fs, &empty), b"");

    cleanup(&fs, &work);
}

/// **マルチパートアップロード**が実サーバーで完了すること。
///
/// パートサイズ（8 MiB）を超える本文を書くと `CreateMultipartUpload` →
/// `UploadPart`×n → `CompleteMultipartUpload` の経路に入る。最終パートが 5 MiB 未満でも
/// 通ることを含めて確かめる（S3 の「最終パート以外は 5 MiB 以上」の制約）。
#[test]
#[ignore]
fn live_multipart_upload_completes() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    // 8 MiB を超える＝2 パート以上。最終パートは 1 MiB。
    let size = 9 * 1024 * 1024;
    let body: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let big = work.join("big.bin");
    write_file(&fs, &big, &body);

    assert_eq!(
        fs.get_item(&big).expect("get_item").size,
        size as u64,
        "マルチパートで送った全長が一致すること"
    );
    let downloaded = read_file(&fs, &big);
    assert_eq!(downloaded.len(), body.len());
    assert!(downloaded == body, "内容がバイト単位で一致すること");

    cleanup(&fs, &work);
}

/// 非 ASCII と記号を含むキーが往復すること（署名の正規 URI と URL の一致確認）。
///
/// `&` は応答 XML では実体参照で返るため、**解析側の実体参照の扱い**も同時に見ている。
#[test]
#[ignore]
fn live_special_characters_in_keys_round_trip() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tricky = [
        "a & b.txt",
        "資料 メモ.txt",
        "plus+sign.txt",
        "100% done.txt",
    ];
    for name in tricky {
        write_file(&fs, &work.join(name), name.as_bytes());
    }

    let mut listed = names(&fs, &work);
    listed.sort();
    let mut expected: Vec<String> = tricky.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        listed, expected,
        "記号・非 ASCII のキーが一覧で復元されること"
    );

    for name in tricky {
        assert_eq!(read_file(&fs, &work.join(name)), name.as_bytes());
    }

    cleanup(&fs, &work);
}

// ─── サーバーサイド転送と衝突解決 ────────────────────────────────────

/// サーバーサイド `CopyObject` によるコピーと、**衝突時に確認を出す**こと。
#[test]
#[ignore]
fn live_copy_resolves_conflicts() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let src_dir = work.join("src");
    let dst_dir = work.join("dst");
    mkdir(writable, &src_dir).expect("create_dir src");
    mkdir(writable, &dst_dir).expect("create_dir dst");
    write_file(&fs, &src_dir.join("a.txt"), b"source");

    // 衝突なし: そのままコピーされる。
    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items");
    assert_eq!(read_file(&fs, &dst_dir.join("a.txt")), b"source");

    // 衝突あり + Skip: 既存が保たれる（S3 の CopyObject は無条件上書きなので、
    // ここを踏み外すと黙って壊れる）。
    write_file(&fs, &dst_dir.join("a.txt"), b"existing");
    let ui = FixedChoice(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items (skip)");
    assert_eq!(
        read_file(&fs, &dst_dir.join("a.txt")),
        b"existing",
        "Skip を選んだら既存が保たれること"
    );

    // 衝突あり + Overwrite: 上書きされる。
    let ui = FixedChoice(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .copy_items(
            &[src_dir.join("a.txt")],
            None,
            None,
            &dst_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("copy_items (overwrite)");
    assert_eq!(read_file(&fs, &dst_dir.join("a.txt")), b"source");

    cleanup(&fs, &work);
}

/// フォルダーごとの移動（コピー＋削除）が配下ごと成立すること。
#[test]
#[ignore]
fn live_moves_a_folder_with_its_contents() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tree = work.join("tree");
    let nested = tree.join("nested");
    mkdir(writable, &tree).expect("create_dir tree");
    mkdir(writable, &nested).expect("create_dir nested");
    write_file(&fs, &tree.join("top.txt"), b"top");
    write_file(&fs, &nested.join("deep.txt"), b"deep");

    let dest = work.join("moved");
    mkdir(writable, &dest).expect("create_dir dest");

    let ui = FixedChoice(OverwriteChoice::Cancel);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable
        .move_items(
            std::slice::from_ref(&tree),
            None,
            None,
            &dest,
            None,
            &mut conflict,
            None,
            None,
        )
        .expect("move_items");

    assert!(!fs.exists(&tree), "移動元は消えること");
    assert_eq!(read_file(&fs, &dest.join("tree").join("top.txt")), b"top");
    assert_eq!(
        read_file(&fs, &dest.join("tree").join("nested").join("deep.txt")),
        b"deep",
        "入れ子も相対キーを保って移ること"
    );

    cleanup(&fs, &work);
}

/// 改名（同じ親の中でのコピー＋削除）。
#[test]
#[ignore]
fn live_renames_a_file() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let before = work.join("before.txt");
    write_file(&fs, &before, b"renamed");
    writable.rename(&before, "after.txt", None).expect("rename");

    assert!(!fs.exists(&before));
    assert_eq!(read_file(&fs, &work.join("after.txt")), b"renamed");

    cleanup(&fs, &work);
}

/// フォルダーの再帰削除（S3 に再帰削除は無く、配下のキーを 1 件ずつ消す）。
#[test]
#[ignore]
fn live_deletes_a_folder_recursively() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let tree = work.join("to-delete");
    mkdir(writable, &tree).expect("create_dir");
    write_file(&fs, &tree.join("a.txt"), b"a");
    write_file(&fs, &tree.join("sub").join("b.txt"), b"b");

    writable
        .delete_items(std::slice::from_ref(&tree), None, None, None, None)
        .expect("delete_items");
    assert!(!fs.exists(&tree), "フォルダーごと消えること");
    assert!(
        !fs.exists(&tree.join("sub").join("b.txt")),
        "配下も消えること"
    );

    cleanup(&fs, &work);
}

/// **バケットの作成・削除は理由の分かるエラーで止まること**（誤操作でバケットが消えない）。
#[test]
#[ignore]
fn live_bucket_level_operations_are_rejected() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let writable = fs.as_writable().expect("S3 is writable");

    let err =
        mkdir(writable, Path::new("/should-not-be-created")).expect_err("ルート直下の作成は止まる");
    assert!(err.to_string().contains("bucket"), "got {err}");

    let err = writable
        .delete_items(
            &[PathBuf::from(format!("/{}", config.bucket))],
            None,
            None,
            None,
            None,
        )
        .expect_err("バケットの削除は止まる");
    assert!(err.to_string().contains("bucket"), "got {err}");
}

// ─── GUI 検証の下ごしらえ ────────────────────────────────────────────

/// 接続プロファイルと資格情報を**実際の保存先へ**登録する（GUI 検証用）。
///
/// 接続ダイアログは自己描画のコントロールを含み合成キー入力が届かないため、GUI から
/// `s3://` を開く検証にはあらかじめ登録済みの接続が要る。このテストを走らせてから
/// アプリを `s3://KEY@host:port/bucket` で起動する。
///
/// **他のテストと違い実データ領域へ書く**ので、環境変数が揃っているときだけ動く。
#[test]
#[ignore]
fn live_register_connection_for_gui() {
    let config = live_or_skip!();
    let connections = S3Connections::new();
    connections
        .probe_auth(
            &config.host,
            config.port,
            config.secure,
            Some(config.bucket.as_str()),
            &config.credential(),
        )
        .expect("probe_auth（資格情報の事前検証）");
    connections
        .register(
            &config.host,
            config.port,
            config.secure,
            config.credential(),
            true,
        )
        .expect("register");

    // 登録直後に、キャッシュを介さない経路（別インスタンス）で解決できること
    // ＝ プロファイル JSON と DPAPI 資格情報が実際に永続化されている。
    let fresh = S3Connections::new();
    let fs = fresh
        .resolve(
            &config.host,
            config.port,
            &config.access_key_id,
            config.secure,
        )
        .expect("保存済みプロファイル／資格情報から解決できること");
    let buckets = collect_directory(fs.as_ref(), Path::new("/")).expect("list_directory");
    assert!(
        buckets.iter().any(|b| b.name == config.bucket),
        "復元した接続でバケット一覧が取れること: {:?}",
        buckets.iter().map(|b| &b.name).collect::<Vec<_>>()
    );
    eprintln!(
        "登録しました: s3{}://{}@{}:{}/{}",
        if config.secure { "" } else { "http" },
        config.access_key_id,
        config.host,
        config.port,
        config.bucket
    );
}

/// #2627: 実サーバーで `create_file` が既存キーの中身を変えない（`If-None-Match: *` → 412）こと。
#[test]
#[ignore]
fn live_exclusive_create_keeps_existing_content() {
    let config = live_or_skip!();
    let fs = config.filesystem();
    let work = config.work_dir();
    let writable = fs.as_writable().expect("S3 is writable");
    mkdir(writable, &work).expect("create_dir");

    let existing = work.join("exists.txt");
    write_file(&fs, &existing, b"original");

    let result = writable.create_file(&work, "exists.txt", None);
    let content = read_file(&fs, &existing);
    let created = writable.create_file(&work, "fresh.txt", None);

    let fresh_exists = fs.exists(&work.join("fresh.txt"));
    cleanup(&fs, &work);

    assert!(
        matches!(result, Err(AppError::AlreadyExists(_))),
        "got {result:?}"
    );
    assert_eq!(content, b"original", "existing content must be untouched");
    assert!(created.is_ok(), "a new name must be created: {created:?}");
    assert!(fresh_exists);
}
