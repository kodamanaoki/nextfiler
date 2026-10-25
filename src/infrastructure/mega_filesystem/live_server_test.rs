//! 実 MEGA アカウントに対するライブ検証（#2536、`#[ignore]`・CI 非対象）。
//!
//! モック（mockito）は**こちらが決めた応答**しか返さないため、ここは本物の MEGA に対して
//! end-to-end で確かめる。特に「同名のノードを拒まない」「`p` に `v:4` / `f` に `ca:1` を付けると
//! 新ノードが返らない・古いツリーが返る」「上書きで新ノードができる」「CTR 復号と condensed MAC の
//! 一致」など、**実測で見つけた癖**を FS が正しく扱えているかはここでしか分からない。
//!
//! # 資格情報は保存済みセッションを再開する（パスワードを使わない）
//!
//! アプリで一度「MEGA に接続」して保存したセッション（DPAPI）を `MegaConnections::resolve` で
//! 再開する。**パスワードも 2 段階認証コードも環境変数に載せない**:
//!
//! ```text
//! set NEXTFILER_MEGA_LOGIN=<アプリで接続したときのメールアドレス>
//! cargo test --lib mega_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `*` を渡すと**登録済みの MEGA 接続がちょうど 1 つならそれ**を使う（`resolve("")` と同じ規則。
//! 複数あれば曖昧として失敗する）。ログイン名をコマンド行に書かずに済む。
//!
//! 環境変数が未設定なら**テストは何も検証せずに成功で抜ける**。
//!
//! # 触るのは自分で作ったフォルダーの中だけ
//!
//! Cloud Drive のルート直下に `nf-live-<時刻>-<pid>-<tag>` を作り、その中だけで操作する。
//! 終わったら（panic でも）**恒久削除**で消すので、ごみ箱にも残らない。既存の項目には触れない。
//! 書き込みは実データ領域（保存済みセッション）を**読むだけ**で、接続プロファイルは変えない。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, WritableFileSystem, collect_directory};
use crate::domain::job_ui::{ConflictInfo, ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::infrastructure::mega_filesystem::tree::MegaTree;
use crate::infrastructure::mega_filesystem::{MegaConnections, MegaFileSystem};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 複数チャンクにまたがる大きさ（チャンクは先頭 128 KiB から 1 MiB まで伸びる。約 5 MiB なら
/// 境界を何本も越える）。端数を付けて最後のチャンクが半端になるようにする。
const MULTI_CHUNK_LEN: usize = 5 * 1024 * 1024 + 123;

/// 環境変数からログイン名を読む。無ければ `None`（テストはスキップ）。`*` は空のログイン名
/// （登録済みの唯一の接続）に読み替える。
fn login_from_env() -> Option<String> {
    std::env::var("NEXTFILER_MEGA_LOGIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| if s.trim() == "*" { String::new() } else { s })
}

/// 環境変数が無ければ呼び出し側がスキップする。
macro_rules! live_or_skip {
    () => {
        match login_from_env() {
            Some(login) => open_fs(&login),
            None => {
                eprintln!("NEXTFILER_MEGA_LOGIN が未設定のためスキップします");
                return;
            }
        }
    };
}

/// 保存済みの接続を解決して FS を得る（セッションの再開は最初の操作で行われる）。
fn open_fs(login: &str) -> Arc<MegaFileSystem> {
    MegaConnections::new()
        .resolve(login)
        .unwrap_or_else(|e| panic!("保存済みの接続を解決できない（アプリで接続してから）: {e}"))
}

/// 常に指定の選択を返す競合 UI。
struct FixedChoice(OverwriteChoice);

impl JobUiDelegate for FixedChoice {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}

/// このテスト実行専用の作業フォルダー。**破棄時（panic でも）に恒久削除で消す**。
struct WorkDir {
    fs: Arc<MegaFileSystem>,
    path: PathBuf,
}

impl WorkDir {
    /// Cloud Drive のルート直下に `nf-live-<時刻>-<pid>-<tag>` を作る（テストごとに別名にして独立させる）。
    fn create(fs: &Arc<MegaFileSystem>, tag: &str) -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("nf-live-{secs}-{}-{tag}", std::process::id());
        let path = writable(fs)
            .create_dir(Path::new("/"), &name, None)
            .expect("作業フォルダーの作成");
        Self {
            fs: fs.clone(),
            path,
        }
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        mkdir(&self.fs, &self.path, name)
    }

    /// 直下の `name` の項目（境界パスは**一覧の行**から取る。名前で組まない）。
    fn item(&self, name: &str) -> FileItem {
        find(&self.fs, &self.path, name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Some(w) = self.fs.as_writable() {
            let _ = w.delete_items_permanently(
                std::slice::from_ref(&self.path),
                None,
                None,
                None,
                None,
            );
        }
    }
}

fn writable(fs: &MegaFileSystem) -> &dyn WritableFileSystem {
    fs.as_writable().expect("MEGA is writable")
}

fn mkdir(fs: &MegaFileSystem, parent: &Path, name: &str) -> PathBuf {
    writable(fs)
        .create_dir(parent, name, None)
        .unwrap_or_else(|e| panic!("create_dir {name}: {e}"))
}

/// `path`（新規は `親の連鎖/名前`、既存は一覧の行の境界パス）へ書く。
fn write_file(fs: &MegaFileSystem, path: &Path, body: &[u8], hint: bool) {
    let mut writer = writable(fs)
        .open_write(path, hint.then_some(body.len() as u64), None, None)
        .expect("open_write");
    // 小さく刻んで書く（チャンネル経由のストリームを実際に通す）。
    for chunk in body.chunks(64 * 1024) {
        writer.write_all(chunk).expect("write_all");
    }
    writer.flush().expect("flush");
}

/// 最後まで読む。**読み切るので condensed MAC の照合まで通る**（不一致なら `read_to_end` が失敗する）。
fn read_file(fs: &MegaFileSystem, path: &Path) -> Vec<u8> {
    let mut reader = fs.open_read(path).expect("open_read");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read_to_end");
    body
}

fn list(fs: &MegaFileSystem, dir: &Path) -> Vec<FileItem> {
    collect_directory(fs, dir).expect("list_directory")
}

fn names(fs: &MegaFileSystem, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = list(fs, dir).into_iter().map(|i| i.name).collect();
    v.sort();
    v
}

fn find(fs: &MegaFileSystem, dir: &Path, name: &str) -> FileItem {
    list(fs, dir)
        .into_iter()
        .find(|i| i.name == name)
        .unwrap_or_else(|| panic!("{name} が {} の一覧に無い", dir.display()))
}

fn copy(
    fs: &MegaFileSystem,
    srcs: &[PathBuf],
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .copy_items(srcs, None, None, dest, None, &mut conflict, None, None)
        .map(|_| ())
}

fn mv(
    fs: &MegaFileSystem,
    srcs: &[PathBuf],
    dest: &Path,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoice(choice);
    let mut conflict = ConflictResolver::new(&ui, false);
    writable(fs)
        .move_items(srcs, None, None, dest, None, &mut conflict, None, None)
        .map(|_| ())
}

/// 再現性のある疑似乱数バイト列（圧縮されにくい本文）。
fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64 ^ seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

// ─── 一覧・作成 ──────────────────────────────────────────────────────

/// ルートが一覧でき、作ったフォルダーが一覧に出る。同名のフォルダー・ファイルの作成は
/// **サーバーが拒まない**ので、FS が事前確認で `AlreadyExists` にすること。
#[test]
#[ignore]
fn live_list_create_and_reject_duplicates() {
    let fs = live_or_skip!();
    list(&fs, Path::new("/"));

    let work = WorkDir::create(&fs, "create");
    assert!(
        fs.get_item(&work.path)
            .expect("get_item")
            .name
            .starts_with("nf-live-"),
        "作ったフォルダーを引ける"
    );
    assert!(
        names(&fs, Path::new("/"))
            .iter()
            .any(|n| n.starts_with("nf-live-")),
        "ルートの一覧に作業フォルダーが出る"
    );
    assert!(list(&fs, &work.path).is_empty(), "作りたての中は空");

    let sub = work.mkdir("sub");
    assert!(fs.try_exists(&sub).expect("try_exists"));
    let err = writable(&fs)
        .create_dir(&work.path, "sub", None)
        .expect_err("同名のフォルダーは作れない");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    let file = writable(&fs)
        .create_file(&work.path, "empty.txt", None)
        .expect("create_file");
    assert_eq!(fs.get_item(&file).expect("get_item").size, 0);
    let err = writable(&fs)
        .create_file(&work.path, "empty.txt", None)
        .expect_err("同名のファイルは作れない");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    assert_eq!(names(&fs, &work.path), vec!["empty.txt", "sub"]);
}

// ─── 転送 ────────────────────────────────────────────────────────────

/// 0 バイト・小・複数チャンク（約 5 MiB）の書き込みと読み戻しが一致する（読み戻しは MAC 照合込み）。
/// サイズを知らせる書き方と知らせない書き方（一時ファイルへ溜める）の両方。
#[test]
#[ignore]
fn live_upload_download_roundtrip() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "xfer");

    let cases: [(&str, Vec<u8>, bool); 5] = [
        ("zero.bin", Vec::new(), true),
        ("small.bin", pattern(1000, 1), true),
        ("small-nohint.bin", pattern(1000, 2), false),
        ("multi.bin", pattern(MULTI_CHUNK_LEN, 3), true),
        ("multi-nohint.bin", pattern(MULTI_CHUNK_LEN, 4), false),
    ];
    for (name, body, hint) in &cases {
        write_file(&fs, &work.path.join(name), body, *hint);
    }

    for (name, body, _) in &cases {
        let item = work.item(name);
        assert_eq!(item.size, body.len() as u64, "{name} のサイズ");
        assert_eq!(&read_file(&fs, &item.path), body, "{name} の中身");
    }
}

// ─── 改名・移動・コピー ──────────────────────────────────────────────

/// 改名・移動・サーバー側コピー（`copy_items`）。同名の衝突は競合ダイアログの選択に従う。
#[test]
#[ignore]
fn live_rename_move_and_copy() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "ops");
    let body = pattern(300_000, 5);
    write_file(&fs, &work.path.join("a.bin"), &body, true);
    let src = work.mkdir("src");
    let dst = work.mkdir("dst");

    // 改名: 衝突は拒む。
    let a = work.item("a.bin").path;
    writable(&fs).rename(&a, "b.bin", None).expect("rename");
    assert_eq!(
        names(&fs, &work.path),
        vec!["b.bin", "dst", "src"],
        "改名後の一覧"
    );
    write_file(&fs, &work.path.join("other.bin"), b"x", true);
    let b = work.item("b.bin").path;
    let err = writable(&fs)
        .rename(&b, "other.bin", None)
        .expect_err("同名への改名は拒む");
    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");

    // 移動: src へ。元から消える。
    mv(&fs, &[b], &src, OverwriteChoice::Cancel).expect("move");
    assert!(!names(&fs, &work.path).contains(&"b.bin".to_string()));
    let moved = find(&fs, &src, "b.bin");
    assert_eq!(read_file(&fs, &moved.path), body, "移動後の中身");

    // コピー: dst へ。元は残り、両方とも同じ中身で読める。
    copy(
        &fs,
        std::slice::from_ref(&moved.path),
        &dst,
        OverwriteChoice::Cancel,
    )
    .expect("copy");
    assert_eq!(names(&fs, &src), vec!["b.bin"]);
    let copied = find(&fs, &dst, "b.bin");
    assert_ne!(copied.path, moved.path, "コピーは別ノード");
    assert_eq!(read_file(&fs, &copied.path), body, "コピーの中身");

    // 同名へコピー → 上書き（競合ダイアログの選択）。1 件のまま・中身は新しい方。
    let newer = pattern(1234, 6);
    write_file(&fs, &work.path.join("newer.bin"), &newer, true);
    let newer_item = work.item("newer.bin");
    writable(&fs)
        .rename(&newer_item.path, "b.bin", None)
        .expect("rename to b.bin");
    let newer_item = work.item("b.bin");
    copy(&fs, &[newer_item.path], &dst, OverwriteChoice::Overwrite).expect("copy overwrite");
    assert_eq!(names(&fs, &dst), vec!["b.bin"], "上書きは 1 件のまま");
    assert_eq!(
        read_file(&fs, &find(&fs, &dst, "b.bin").path),
        newer,
        "上書き後の中身"
    );
}

/// 既存ファイルへ `open_write` すると中身が置き換わり、一覧には 1 件だけ残る
/// （`ov` で新ノードができ、旧ノードは一覧から消える。ハンドルは変わる）。
#[test]
#[ignore]
fn live_overwrite_with_open_write() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "ow");
    write_file(&fs, &work.path.join("f.bin"), &pattern(2000, 7), true);
    let before = work.item("f.bin");

    let newer = pattern(MULTI_CHUNK_LEN, 8);
    write_file(&fs, &before.path, &newer, true);

    assert_eq!(names(&fs, &work.path), vec!["f.bin"], "1 件のまま");
    let after = work.item("f.bin");
    assert_eq!(after.size, newer.len() as u64);
    assert_ne!(after.path, before.path, "上書きでハンドルが変わる");
    assert_eq!(read_file(&fs, &after.path), newer);
}

// ─── 削除 ────────────────────────────────────────────────────────────

/// ごみ箱の中のノードの属性（`rr` の有無を見る。#2756）。ツリーを直に取って引く。
fn raw_attributes(fs: &MegaFileSystem, handle: &str) -> Option<serde_json::Value> {
    let raw = crate::infrastructure::async_utils::block_on_async(fs.client().fetch_nodes(None))
        .expect("block_on_async")
        .expect("f");
    let session = fs.client().session().expect("session");
    MegaTree::from_fetch(raw, &session)
        .get(handle)
        .and_then(|n| n.attributes.clone())
}

fn last_segment(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// 通常の削除（ごみ箱へ）は復元の鍵（正規の連鎖）を返し、`restore_trashed` で元の場所へ戻る
/// （#2756）。親子を別々に消したときは、親がごみ箱に居る間は子を戻さず、親→子の順なら戻る。
/// 恒久削除は一覧から消える。
#[test]
#[ignore]
fn live_delete_to_trash_restore_and_permanently() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "del");
    write_file(&fs, &work.path.join("t.bin"), b"trash", true);
    write_file(&fs, &work.path.join("p.bin"), b"perm", true);
    let folder = work.mkdir("folder");
    write_file(&fs, &folder.join("inner.bin"), b"inner", true);
    assert!(writable(&fs).supports_permanent_delete());
    assert!(writable(&fs).supports_trash_restore());

    let t = work.item("t.bin").path;
    let trashed = writable(&fs)
        .delete_items(std::slice::from_ref(&t), None, None, None, None)
        .expect("delete_items");
    assert_eq!(trashed.len(), 1);
    assert_eq!(trashed[0].trash, t, "鍵は削除時の正規の連鎖");
    assert_eq!(names(&fs, &work.path), vec!["folder", "p.bin"]);
    // 実測（docs の根拠）: 素の `m` では属性 `rr`（元の親）は付かない。付くようになったら、実装が
    // 鍵から元の親を取る設計を見直す価値がある。
    let attributes = raw_attributes(&fs, &last_segment(&t)).expect("ごみ箱のノードの属性");
    assert!(attributes.get("rr").is_none(), "{attributes:?}");

    let (outcome, result) = writable(&fs).restore_trashed(&trashed, None, None, None);
    result.expect("restore_trashed");
    assert_eq!(outcome.restored, std::slice::from_ref(&t));
    assert_eq!(names(&fs, &work.path), vec!["folder", "p.bin", "t.bin"]);
    assert_eq!(work.item("t.bin").path, t, "同じハンドルで戻る");
    assert_eq!(read_file(&fs, &t), b"trash");

    // 子→親の順に別々に消す。
    let inner = find(&fs, &folder, "inner.bin").path;
    let inner_key = writable(&fs)
        .delete_items(std::slice::from_ref(&inner), None, None, None, None)
        .expect("delete inner");
    let folder_key = writable(&fs)
        .delete_items(std::slice::from_ref(&folder), None, None, None, None)
        .expect("delete folder");
    let (outcome, result) = writable(&fs).restore_trashed(&inner_key, None, None, None);
    assert!(
        matches!(result, Err(AppError::MegaError(_))),
        "親がごみ箱に居る間は戻さない: {result:?}"
    );
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    let both: Vec<_> = folder_key.iter().chain(&inner_key).cloned().collect();
    let (outcome, result) = writable(&fs).restore_trashed(&both, None, None, None);
    result.expect("親→子の順で戻る");
    assert_eq!(outcome.restored.len(), 2);
    assert_eq!(names(&fs, &folder), vec!["inner.bin"]);

    writable(&fs)
        .delete_items_permanently(&[work.item("p.bin").path], None, None, None, None)
        .expect("delete_items_permanently");
    writable(&fs)
        .delete_items_permanently(&[work.item("folder").path], None, None, None, None)
        .expect("フォルダーの恒久削除（配下ごと）");
    assert_eq!(
        names(&fs, &work.path),
        vec!["t.bin"],
        "戻した t.bin だけが残る"
    );
}

/// 元の場所に同名があれば戻さず `AlreadyExists`（サーバーは同名を拒まないので、送ると並ぶ）。
/// 同名を退けた後なら戻る。
#[test]
#[ignore]
fn live_restore_refuses_name_conflict() {
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "restore-conflict");
    write_file(&fs, &work.path.join("c.bin"), b"old", true);
    let trashed = writable(&fs)
        .delete_items(&[work.item("c.bin").path], None, None, None, None)
        .expect("delete_items");
    write_file(&fs, &work.path.join("c.bin"), b"new", true);

    let (outcome, result) = writable(&fs).restore_trashed(&trashed, None, None, None);
    assert!(
        matches!(&result, Err(AppError::AlreadyExists(n)) if n == "c.bin"),
        "{result:?}"
    );
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    assert_eq!(names(&fs, &work.path), vec!["c.bin"], "並ばない");
    assert_eq!(read_file(&fs, &work.item("c.bin").path), b"new");

    // 同名を退けると戻る（ごみ箱に残さない後始末も兼ねる）。
    writable(&fs)
        .rename(&work.item("c.bin").path, "c-new.bin", None)
        .expect("rename");
    writable(&fs)
        .restore_trashed(&trashed, None, None, None)
        .1
        .expect("restore after rename");
    assert_eq!(names(&fs, &work.path), vec!["c-new.bin", "c.bin"]);
    assert_eq!(read_file(&fs, &work.item("c.bin").path), b"old");
}

// ─── 他のクライアントの変更の反映（sc。#2757） ───────────────────────

/// 別の FS（別のツリー）での作成・改名・移動・アップロード・上書き・ごみ箱送り・恒久削除が、
/// 間隔を過ぎた `sc` の差分で見える。観測側は `f` を最初の 1 回しか送らない。
#[test]
#[ignore]
fn live_sc_reflects_other_changes() {
    let Some(login) = login_from_env() else {
        eprintln!("NEXTFILER_MEGA_LOGIN が未設定のためスキップします");
        return;
    };
    let base = open_fs(&login);
    let work = WorkDir::create(&base, "sc");

    // 同じセッションで、間隔を縮めた観測側と、変更を入れる側の 2 つのツリーを持つ。
    let observer = MegaFileSystem::new(base.client().clone(), login.clone())
        .with_poll_interval(Duration::from_secs(1));
    let settle = || std::thread::sleep(Duration::from_millis(1200));
    assert!(list(&observer, &work.path).is_empty());

    let x = mkdir(&base, &work.path, "x");
    let y = mkdir(&base, &work.path, "y");
    mkdir(&base, &y, "inner");
    // 間隔内に手元のツリーを使うことは単体テストが見る（ここでは作成の往復だけで間隔を越える）。
    settle();
    assert_eq!(names(&observer, &work.path), vec!["x", "y"], "作成");

    writable(&base).rename(&x, "x2", None).expect("rename");
    mv(
        &base,
        std::slice::from_ref(&y),
        &x,
        OverwriteChoice::Overwrite,
    )
    .expect("move");
    let file = work.path.join("f.bin");
    write_file(&base, &file, b"v1", true);
    let file = work.item("f.bin").path;
    write_file(&base, &file, b"v2", true);
    settle();
    assert_eq!(
        names(&observer, &work.path),
        vec!["f.bin", "x2"],
        "改名・移動・上書き"
    );
    let x2 = find(&observer, &work.path, "x2").path;
    assert_eq!(names(&observer, &x2), vec!["y"], "移動先");
    let moved_y = find(&observer, &x2, "y").path;
    assert_eq!(
        names(&observer, &moved_y),
        vec!["inner"],
        "移動した配下も残る"
    );
    let observed_file = find(&observer, &work.path, "f.bin").path;
    assert_eq!(
        read_file(&observer, &observed_file),
        b"v2",
        "上書き後の内容"
    );

    let current = work.item("f.bin").path;
    writable(&base)
        .delete_items(std::slice::from_ref(&current), None, None, None, None)
        .expect("trash");
    let x2_base = work.item("x2").path;
    writable(&base)
        .delete_items_permanently(std::slice::from_ref(&x2_base), None, None, None, None)
        .expect("permanent delete");
    settle();
    assert!(
        names(&observer, &work.path).is_empty(),
        "ごみ箱送り・恒久削除"
    );

    assert_eq!(
        observer.full_fetch_count(),
        1,
        "差分で追いつき、取り直さない"
    );
}

// ─── sc（アクションパケット。#2757）の実測プローブ ──────────────────

/// パケットの要約（暗号文・鍵は出さない）。
fn summarize_packet(packet: &serde_json::Value) -> String {
    let kind = packet["a"].as_str().unwrap_or("?");
    let mut keys: Vec<&str> = packet
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort();
    let mut out = format!("{kind} keys={keys:?}");
    if let Some(n) = packet["n"].as_str() {
        out.push_str(&format!(" n={n}"));
    }
    if let Some(m) = packet.get("m") {
        out.push_str(&format!(" m={m}"));
    }
    for list in ["f", "f2"] {
        if let Some(nodes) = packet["t"][list].as_array() {
            let shown: Vec<String> = nodes
                .iter()
                .map(|n| {
                    format!(
                        "{}<-{} t{}",
                        n["h"].as_str().unwrap_or("?"),
                        n["p"].as_str().unwrap_or(""),
                        n["t"]
                    )
                })
                .collect();
            out.push_str(&format!(" t.{list}={shown:?}"));
        }
    }
    out
}

/// `sn` から追いつくまで sc を引き、各応答の所要時間と中身の要約を出す。最後の `sn` を返す。
fn drain_sc(fs: &MegaFileSystem, mut sn: String, label: &str) -> String {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::client::ActionFetch;
    for round in 0..10 {
        let started = std::time::Instant::now();
        let fetched = block_on_async(fs.client().fetch_actions(&sn, None))
            .and_then(|r| r)
            .unwrap_or_else(|e| panic!("sc ({label}): {e}"));
        let elapsed = started.elapsed();
        let ActionFetch::Batch(batch) = fetched else {
            panic!("sc ({label}): resync requested");
        };
        eprintln!(
            "[sc {label} #{round}] {elapsed:?} packets={} ir={} w={} sn={:?}",
            batch.packets.len(),
            batch.incomplete,
            batch.wait_url.is_some(),
            batch.sn
        );
        for packet in &batch.packets {
            eprintln!("    {}", summarize_packet(packet));
        }
        if let Some(next) = batch.sn {
            sn = next;
        }
        if batch.wait_url.is_some() || (!batch.incomplete && batch.packets.is_empty()) {
            break;
        }
    }
    sn
}

/// sc の応答の形と時間を実測する（自分の操作のエコーを含む）。値は `--nocapture` で読む。
#[test]
#[ignore]
fn live_sc_probe_packet_shapes() {
    use crate::infrastructure::async_utils::block_on_async;
    let fs = live_or_skip!();
    let work = WorkDir::create(&fs, "scprobe");
    let started = std::time::Instant::now();
    let raw = block_on_async(fs.client().fetch_nodes(None))
        .and_then(|r| r)
        .expect("f");
    eprintln!("[f] {:?} nodes={}", started.elapsed(), raw.nodes.len());
    let mut sn = drain_sc(&fs, raw.sn, "caught-up");
    sn = drain_sc(&fs, sn, "caught-up-again");

    let a = mkdir(&fs, &work.path, "a");
    let b = mkdir(&fs, &work.path, "b");
    mkdir(&fs, &a, "child");
    sn = drain_sc(&fs, sn, "mkdir a, b, a/child");

    writable(&fs).rename(&b, "b2", None).expect("rename");
    sn = drain_sc(&fs, sn, "rename b -> b2");

    let b2 = work.item("b2").path;
    mv(
        &fs,
        std::slice::from_ref(&a),
        &b2,
        OverwriteChoice::Overwrite,
    )
    .expect("move");
    sn = drain_sc(&fs, sn, "move a (with child) into b2");

    let file = work.path.join("f.bin");
    write_file(&fs, &file, b"v1", true);
    sn = drain_sc(&fs, sn, "upload f.bin");
    let file = work.item("f.bin").path;
    write_file(&fs, &file, b"v2", true);
    sn = drain_sc(&fs, sn, "overwrite f.bin");

    let file = work.item("f.bin").path;
    writable(&fs)
        .delete_items(std::slice::from_ref(&file), None, None, None, None)
        .expect("trash");
    sn = drain_sc(&fs, sn, "trash f.bin");

    writable(&fs)
        .delete_items_permanently(std::slice::from_ref(&b2), None, None, None, None)
        .expect("permanent delete");
    drain_sc(&fs, sn, "permanently delete b2");
}

// ─── 大規模アカウントの実測（#2757） ────────────────────────────────

/// `f` で全体を取って復号し、所要時間（通信＋JSON 解釈 / 復号）を出す。
fn measure_full_fetch(fs: &MegaFileSystem, label: &str) -> MegaTree {
    use crate::infrastructure::async_utils::block_on_async;
    let session = fs.client().session().expect("session");
    let started = std::time::Instant::now();
    let raw = block_on_async(fs.client().fetch_nodes(None))
        .and_then(|r| r)
        .expect("f");
    let fetched = started.elapsed();
    let nodes = raw.nodes.len();
    let decrypt_started = std::time::Instant::now();
    let tree = MegaTree::from_fetch(raw, &session);
    eprintln!(
        "[f {label}] nodes={nodes} f+parse={fetched:?} decrypt={:?}",
        decrypt_started.elapsed()
    );
    tree
}

/// `tree.sn` から追いつくまで sc を引いて `tree` へ適用し、所要時間（通信 / 適用）を出す。
fn measure_catch_up(fs: &MegaFileSystem, tree: &mut MegaTree, label: &str) {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::client::ActionFetch;
    let session = fs.client().session().expect("session");
    let (mut network, mut apply) = (Duration::ZERO, Duration::ZERO);
    let (mut responses, mut packets) = (0, 0);
    let mut total = crate::infrastructure::mega_filesystem::tree::ApplySummary::default();
    loop {
        let started = std::time::Instant::now();
        let fetched = block_on_async(fs.client().fetch_actions(&tree.sn, None))
            .and_then(|r| r)
            .expect("sc");
        network += started.elapsed();
        let ActionFetch::Batch(batch) = fetched else {
            panic!("sc ({label}): resync requested");
        };
        responses += 1;
        packets += batch.packets.len();
        let started = std::time::Instant::now();
        let summary = tree.apply_actions(&batch.packets, batch.sn, &session);
        apply += started.elapsed();
        total.added += summary.added;
        total.moved += summary.moved;
        total.removed += summary.removed;
        total.updated += summary.updated;
        if !batch.incomplete || responses >= 50 {
            break;
        }
    }
    eprintln!(
        "[sc {label}] responses={responses} packets={packets} network={network:?} apply={apply:?} {total:?} tree_nodes={}",
        tree.len()
    );
}

/// 作業フォルダーに `NEXTFILER_MEGA_BULK`（既定 10000）個のフォルダーを作り、`f`（全量）と `sc`
/// （差分）の所要時間を比べる。値は `--release --nocapture` で読む。作ったものは恒久削除で消す。
#[test]
#[ignore]
fn live_measure_large_tree() {
    use crate::infrastructure::async_utils::block_on_async;
    use crate::infrastructure::mega_filesystem::filesystem::new_folder_node;
    use serde_json::json;
    const BATCH: usize = 1000;
    let fs = live_or_skip!();
    let count: usize = std::env::var("NEXTFILER_MEGA_BULK")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let work = WorkDir::create(&fs, "bulk");
    let parent = last_segment(&work.path);
    let master = fs.client().session().expect("session").master_key;

    let mut tree = measure_full_fetch(&fs, "before");
    let started = std::time::Instant::now();
    for start in (0..count).step_by(BATCH) {
        let nodes: Vec<serde_json::Value> = (start..(start + BATCH).min(count))
            .map(|i| {
                let mut node = new_folder_node(&master, &format!("bulk-{i:05}")).expect("node");
                // 1 回の `p` の中でノードを区別する仮ハンドル（サーバーが振り直す）。
                node["h"] = json!(format!("{i:08}"));
                node
            })
            .collect();
        block_on_async(fs.client().put_nodes(&parent, nodes, None))
            .and_then(|r| r)
            .expect("p");
    }
    eprintln!("[create] {count} folders in {:?}", started.elapsed());

    measure_catch_up(&fs, &mut tree, &format!("after creating {count}"));
    let full = measure_full_fetch(&fs, "after");
    assert_eq!(
        tree.len(),
        full.len(),
        "差分で追いついたツリーと全量が同じ大きさ"
    );
    assert_eq!(tree.children(&parent).len(), count);

    let started = std::time::Instant::now();
    block_on_async(fs.client().delete_node(&parent, None))
        .and_then(|r| r)
        .expect("d");
    eprintln!("[delete] work folder in {:?}", started.elapsed());
    measure_catch_up(&fs, &mut tree, &format!("after deleting {count}"));
    assert!(tree.get(&parent).is_none());
}
