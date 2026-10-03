//! 重複ファイル検索（#879）の走査ジョブ。
//!
//! グループ化そのものは `application::duplicate_finder` のユニットテストが押さえているので、
//! ここは**ジョブとしての振る舞い**——再帰列挙、段階比較が実際に読む量を削っていること、
//! 読めなかったものを黙って落とさないこと、キャンセル、進捗——を見る。
//!
//! 「段階比較になっている」は結果からは分からない（全部を全部と比べても答えは同じ）。
//! **FS の呼び出し記録**（`OpenRead` / `OpenReadBounded`）で、読んでいないことまで確かめる。

use super::super::*;
use crate::application::duplicate_finder::{DuplicateScan, PARTIAL_HASH_BYTES};
use crate::domain::file_system::{ByteProgressScope, FileItem, FileType, ProgressInfo};
use crate::tests::mocks::{CallLog, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const ROOT: &str = r"C:\work";

/// reparse point（シンボリックリンク / ジャンクション）の属性ビット。
const REPARSE: u32 = 0x0000_0400;

fn path(rel: &str) -> PathBuf {
    PathBuf::from(format!(r"{ROOT}\{rel}"))
}

fn file_item(rel: &str, size: u64, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::File, size, None, attributes)
}

fn dir_item(rel: &str, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::Directory, 0, None, attributes)
}

/// `rel` に中身 `data` のファイルを置き、`FileItem`（サイズは実体と同じ）を返す。
fn place(fs: &MockFileSystem, rel: &str, data: &[u8]) -> FileItem {
    fs.set_read_data(path(rel), data.to_vec());
    file_item(rel, data.len() as u64, 0)
}

/// 走査結果を「名前 → 場所」の対応に落とす。
fn locations(scan: &DuplicateScan) -> Vec<(String, String)> {
    scan.groups
        .iter()
        .flat_map(|g| g.files.iter())
        .map(|f| (f.name.clone(), f.location.clone()))
        .collect()
}

fn scan_job(fs: &Arc<MockFileSystem>, collected: &Arc<Mutex<DuplicateScan>>) -> DuplicateScanJob {
    DuplicateScanJob {
        root: PathBuf::from(ROOT),
        fs: fs.clone(),
        collected: collected.clone(),
    }
}

/// ジョブを単体で（ワーカースレッドを介さず）実行する。集めた進捗も返す。
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    run_with(job, token, |_| {})
}

/// 進捗を見ながら実行する（キャンセルを途中で立てる用）。
fn run_with(
    job: &dyn FileJob,
    token: &AtomicBool,
    watch: impl Fn(&ProgressInfo) + Send + Sync,
) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            watch(&info);
            seen.lock().unwrap().push(info);
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };
    (result, seen.into_inner().unwrap())
}

/// 走査結果を「組ごとの名前」に落とす（順序を保ったまま比べる）。
fn group_names(scan: &DuplicateScan) -> Vec<Vec<String>> {
    scan.groups
        .iter()
        .map(|g| g.files.iter().map(|f| f.name.clone()).collect())
        .collect()
}

fn opened_whole(fs: &MockFileSystem, rel: &str) -> bool {
    fs.get_calls().contains(&CallLog::OpenRead(path(rel)))
}

fn opened_head(fs: &MockFileSystem, rel: &str) -> bool {
    fs.get_calls()
        .contains(&CallLog::OpenReadBounded(path(rel), PARTIAL_HASH_BYTES))
}

/// 内容が一致するファイルが組になり、一致しないものは出ない（受け入れ基準 1）。
#[test]
fn identical_files_are_grouped_and_others_are_not() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"same content"),
        place(&fs, "b.txt", b"same content"),
        // 長さが違う＝サイズ群にすら入らない。
        place(&fs, "c.txt", b"different"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = scan_job(&fs, &collected);
    assert_eq!(job.op_type(), file_op::FIND_DUPLICATES);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let scan = collected.lock().unwrap().clone();
    assert_eq!(group_names(&scan), vec![vec!["a.txt", "b.txt"]]);
    assert_eq!(scan.groups[0].size, "same content".len() as u64);
}

/// 先頭ハッシュ（bounded 読み取り）の入口へキャンセルトークンが渡る（#2108）。
///
/// 書庫の読み口（NAS の再開待ち・tar のエントリ境界）はトークンが届いて初めて止められる。
/// `hash_file` が `open_read_bounded` を `None` で呼ぶ変異はここで検出する。
#[test]
fn head_hash_hands_the_cancel_token_to_the_bounded_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"same content"),
        place(&fs, "b.txt", b"same content"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = scan_job(&fs, &collected);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let supplied = fs.open_read_bounded_cancel_supplied.lock().unwrap();
    assert!(
        !supplied.is_empty(),
        "先頭ハッシュは bounded 読み取りを使うはず"
    );
    assert!(
        supplied.iter().all(|&v| v),
        "bounded 読み取りの全呼び出しにキャンセルトークンを渡すべき: {supplied:?}"
    );
}

/// **サイズが同じでも内容が違えば重複ではない**（受け入れ基準 2）。
///
/// 違いを先頭ブロックより**後ろ**に置く。先頭だけを見て判定していればここで落ちる
/// （両者は先頭 64 KiB が完全に同一）。
#[test]
fn same_size_with_different_content_is_not_a_duplicate() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let head = vec![b'x'; PARTIAL_HASH_BYTES as usize];
    let mut a = head.clone();
    a.extend_from_slice(b"tail-A");
    let mut b = head;
    b.extend_from_slice(b"tail-B");
    assert_eq!(a.len(), b.len(), "サイズは同じでなければ検証にならない");

    let items = vec![place(&fs, "a.bin", &a), place(&fs, "b.bin", &b)];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert!(
        scan.groups.is_empty(),
        "末尾だけが違うファイルを重複としてはならない: {:?}",
        group_names(&scan)
    );
    // 先頭が一致したので全体を読む段まで進んだ（＝第 3 段が実際に効いている）。
    assert!(
        opened_whole(&fs, "a.bin") && opened_whole(&fs, "b.bin"),
        "先頭一致の組は全体を読んで判定すべき: {:?}",
        fs.get_calls()
    );
}

/// 先頭ブロックの時点で違えば、**全体は読まない**（第 2 段が候補を削っている）。
#[test]
fn files_differing_in_the_head_are_never_read_in_full() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let size = PARTIAL_HASH_BYTES as usize + 100;
    let a = vec![b'a'; size];
    let b = vec![b'b'; size];
    let items = vec![place(&fs, "a.bin", &a), place(&fs, "b.bin", &b)];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    assert!(collected.lock().unwrap().groups.is_empty());
    assert!(
        opened_head(&fs, "a.bin"),
        "先頭は上限つきで読むべき: {:?}",
        fs.get_calls()
    );
    assert!(
        !opened_whole(&fs, "a.bin") && !opened_whole(&fs, "b.bin"),
        "先頭で違いが出た組を全体まで読んではならない: {:?}",
        fs.get_calls()
    );
}

/// **サイズが一意なファイルは 1 バイトも読まない**（第 1 段が最も効く部分）。
#[test]
fn files_with_a_unique_size_are_never_opened() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"aa"),
        place(&fs, "b.txt", b"bb"),
        place(&fs, "lonely.txt", b"unique length here"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    assert!(
        !opened_head(&fs, "lonely.txt") && !opened_whole(&fs, "lonely.txt"),
        "サイズが一意なファイルを開いてはならない: {:?}",
        fs.get_calls()
    );
}

/// 0 バイトどうしも内容一致として組にする（黙って落とさない）。
#[test]
fn zero_byte_files_are_reported_as_duplicates() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![place(&fs, "x", b""), place(&fs, "y", b"")];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );
    assert_eq!(
        group_names(&collected.lock().unwrap()),
        vec![vec!["x", "y"]]
    );
}

/// サブフォルダーをまたいで探す（重複が同じフォルダーに並んでいるとは限らない）。
#[test]
fn duplicates_are_found_across_subdirectories() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "top.txt", b"payload"), dir_item("sub", 0)],
    );
    fs.set_directory_listing(
        path("sub"),
        vec![
            place(&fs, r"sub\deep.txt", b"payload"),
            dir_item(r"sub\inner", 0),
        ],
    );
    fs.set_directory_listing(
        path(r"sub\inner"),
        vec![place(&fs, r"sub\inner\deepest.txt", b"payload")],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );
    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["top.txt", "deep.txt", "deepest.txt"]],
        "深さに関係なく 1 つの組になるべき"
    );
    // 場所は**走査が下りながら**組み立てた起点からの相対パス。`path.parent()` から導くと、
    // ID ベースのクラウド FS（`gdrive://{id}`）で全行が同じ文字列になり、同名ファイルを
    // 見分けられなくなる（#1164 と同じ、パスの形に寄りかかる判断の罠）。
    assert_eq!(
        locations(&scan),
        vec![
            ("top.txt".to_string(), String::new()),
            ("deep.txt".to_string(), "sub".to_string()),
            ("deepest.txt".to_string(), "sub/inner".to_string()),
        ],
        "起点直下は空・以降は相対パスであるべき"
    );
}

/// reparse point はファイル・フォルダーのどちらも辿らず、件数を数える（#940 と同じ規則）。
///
/// フォルダーを辿ると junction cycle で終わらなくなり、ファイルは独立した複製ではないので
/// 削除候補に出してはいけない。**黙って落とさない**ことまで見る。
#[test]
fn reparse_points_are_skipped_and_counted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let link = {
        fs.set_read_data(path("link.txt"), b"payload".to_vec());
        file_item("link.txt", 7, REPARSE)
    };
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            link,
            dir_item("junction", REPARSE),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "リンクを組に入れてはならない"
    );
    assert_eq!(scan.skipped_links, 2, "ファイルとフォルダーの両方を数える");
    assert!(
        !fs.get_calls()
            .contains(&CallLog::ListDirectory(path("junction"))),
        "ジャンクションの中へ入ってはならない: {:?}",
        fs.get_calls()
    );
}

/// 重複除去ファイル（reparse だが中身を透過的に読める）は候補に入り、同内容の通常ファイルと
/// 組になる。読めない tag（AppExecLink）は従来どおり数えて飛ばす（#2402）。
///
/// 名前代理でない opaque なフォルダー（DFS link）へも降りない。AppExecLink は `Symlink` 型なので
/// 種別の側でも止まるが、DFS link は `Directory` 型なので reparse の判定だけが止める。
///
/// 落ちる条件: 重複検索 `walk` の判定を `is_reparse_point()` に戻す（重複除去が組に入らない）、
/// または `is_link_reparse_point()` へ緩める（DFS link の中の同内容ファイルが組に入る）。
#[test]
fn a_dedup_file_is_a_candidate_but_an_app_exec_link_is_skipped() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(path("dedup.bin"), b"payload".to_vec());
    fs.set_read_data(path("exec.exe"), b"payload".to_vec());
    let dedup = file_item("dedup.bin", 7, REPARSE | 0x20).with_reparse_tag(0x8000_0013);
    let app_exec = {
        let p = path("exec.exe");
        FileItem::new(
            "exec.exe".to_string(),
            p,
            FileType::Symlink,
            7,
            None,
            REPARSE | 0x20,
        )
        .with_reparse_tag(0x8000_001B)
    };
    let dfs_link = dir_item("dfs", REPARSE | 0x10).with_reparse_tag(0x8000_000A);
    fs.set_directory_listing(path("dfs"), vec![place(&fs, r"dfs\b.txt", b"payload")]);
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.txt", b"payload"), dedup, app_exec, dfs_link],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "dedup.bin"]],
        "重複除去ファイルは実体として組に入る"
    );
    assert_eq!(scan.skipped_links, 2, "AppExecLink と DFS link を数える");
}

/// **属性ビットを持たない FS のリンクも対象外にする。**
///
/// SFTP / FTP はリンクを `FileType::Symlink` + `attributes = 0` で返す（属性ビットは
/// ローカル FS だけが立てる）。属性だけを見ていると、これらのリンクは通常ファイルの候補に
/// 入り、`open_read` がサーバー側で参照先を辿るので**実体と同じ組に並ぶ**。ユーザーが
/// リンクを残して実体を消せば参照元が壊れる。
#[test]
fn symlinks_without_the_reparse_attribute_are_skipped_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 参照先と同じ内容が読めるリンク（サーバー側で辿られた状態）。属性は 0。
    fs.set_read_data(path("link.txt"), b"payload".to_vec());
    let link = FileItem::new(
        "link.txt".to_string(),
        path("link.txt"),
        FileType::Symlink,
        7,
        None,
        0,
    );
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            link,
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "リンクを実体と同じ組に並べてはならない"
    );
    assert_eq!(scan.skipped_links, 1);
    assert!(
        !opened_head(&fs, "link.txt") && !opened_whole(&fs, "link.txt"),
        "リンクを読みにいってはならない: {:?}",
        fs.get_calls()
    );
}

/// **「先頭だけ読めない」を「読めない」に畳まない。**
///
/// 逐次読みできない形式（RAR）は上限を超えるエントリの先頭を取り出せず
/// [`AppError::ArchiveEntryTooLarge`] を返す契約（#1094）。読み取り失敗として畳むと、
/// そのエントリは内容が同じでも必ず候補から消え、しかも「読めませんでした」と数えられる
/// ——実際には読めるのに。全体を読んで判定を続けるべき。
#[test]
fn entries_that_cannot_be_read_bounded_fall_back_to_a_whole_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 先頭が一致する 3 件。**1 件目**を「先頭だけは読めない」形式にする——群の途中で諦めると
    // そこから先の候補が記帳を素通りするので、先頭に置いて経路を最大限に通す。
    let size = PARTIAL_HASH_BYTES as usize + 200;
    let data = vec![b'r'; size];
    let items = vec![
        place(&fs, "a.bin", &data),
        place(&fs, "b.bin", &data),
        place(&fs, "c.bin", &data),
    ];
    fs.set_bounded_read_too_large(path("a.bin"));
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.bin", "b.bin", "c.bin"]],
        "先頭だけ読めない側を候補から落としてはならない"
    );
    assert_eq!(
        scan.unreadable_files, 0,
        "読めているものを「読み取れませんでした」に数えてはならない"
    );
    assert!(
        opened_whole(&fs, "a.bin"),
        "上限つきで失敗したら全体を読むべき: {:?}",
        fs.get_calls()
    );

    // **途中の進捗まで見る。** 完了結果だけを見ていると、群末尾の `sync_to` が帳尻を合わせる
    // ので「全部 0 のまま最後に一気に飛ぶ」進捗を緑で通してしまう。
    let byte_progress: Vec<&ProgressInfo> = seen
        .iter()
        .filter(|i| i.byte_scope == ByteProgressScope::Job)
        .collect();
    assert!(
        byte_progress
            .iter()
            .any(|i| i.processed_items > 0 && i.processed_items < 3),
        "全体ハッシュ中に件数が進んでいない: {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_items)
            .collect::<Vec<_>>()
    );
    // **最後の 1 件を読み終えた時点で総量に届いていること**まで見る。群末尾の `sync_to` は
    // 帳尻を合わせてしまうので、「最後にそこへ飛んだ」のか「読みながら積み上がった」のかは
    // 最終値だけでは区別が付かない。総量に達した報告が 2 回（読み終えた時点＋群の切れ目）
    // あることで、記帳が候補ごとに欠けていないと言える——1 件でも先頭ぶんを積み損ねていると、
    // 読み終えた時点の値は総量に届かず 1 回きりになる。
    let total = (size * 3) as u64;
    let reached = byte_progress
        .iter()
        .filter(|i| i.processed_bytes == total)
        .count();
    assert!(
        reached >= 2,
        "読み終えた時点で総量に届いていない（候補ごとに先頭ぶんが欠けている）: {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_bytes)
            .collect::<Vec<_>>()
    );
    let last = byte_progress.last().expect("バイト進捗があるはず");
    assert_eq!(last.processed_bytes, total);
    assert_eq!(last.processed_items, 3);
}

/// 読めなかったフォルダーは飛ばして続けるが、件数は残す。
///
/// 握り潰すと、その枝にある重複を「無い」と伝えることになる。
#[test]
fn unreadable_subdirectory_is_skipped_but_counted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            // listing を設定しない＝列挙が失敗する。
            dir_item("locked", 0),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok(), "配下の 1 枝が読めないだけで失敗にしない");

    let scan = collected.lock().unwrap().clone();
    assert_eq!(group_names(&scan), vec![vec!["a.txt", "b.txt"]]);
    assert_eq!(scan.unreadable_dirs, 1);
    assert!(
        !scan.is_conclusively_empty(),
        "読めなかった枝がある限り「重複はありません」とは言えない"
    );
}

/// **起点そのものが読めないのはジョブの失敗。** 0 件と区別できないと、探せていないのに
/// 「重複はありません」と表示される。
#[test]
fn unreadable_root_fails_the_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_err(), "起点が読めなければ失敗として返すべき");
}

/// 読めなかったファイルは候補から外すが、件数は残す。**重複でないことは確かめられていない。**
#[test]
fn unreadable_file_is_counted_and_does_not_abort_the_scan() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // `ghost.txt` は listing にだけ載せ、read_data は入れない（＝開けない）。
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            file_item("ghost.txt", 7, 0),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok(), "1 件読めないだけで走査全体を捨てない");

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "読めた分の判定は続くべき"
    );
    assert_eq!(scan.unreadable_files, 1);
    assert!(!scan.is_conclusively_empty());
}

/// 走査中にキャンセルできる（受け入れ基準 3）。**途中までの結果は書かない**——
/// まだ調べていない場所にある相手を見落としたまま削除させることになる。
#[test]
fn cancellation_during_the_scan_aborts_without_writing_results() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(true));

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(
        *collected.lock().unwrap(),
        DuplicateScan::default(),
        "キャンセルで途中結果を書いてはならない"
    );
}

/// ハッシュ計算の最中に止めても中断として返る。
///
/// 列挙のループ先頭のチェックだけでは、大きいファイルを 1 つ読んでいる間ずっと止まれない
/// （#643 が変異テストで踏んだ穴と同じ経路）。
#[test]
fn cancellation_during_hashing_aborts_the_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let big = vec![b'x'; 300_000];
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.bin", &big), place(&fs, "b.bin", &big)],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let token = AtomicBool::new(false);
    // 列挙が終わってバイトの分母が出た（＝ハッシュ段に入った）ら止める。
    let (result, _) = run_with(&scan_job(&fs, &collected), &token, |info| {
        if info.byte_scope == ByteProgressScope::Job && info.processed_bytes > 0 {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "ハッシュ計算中のキャンセルも中断として返るべき: {result:?}"
    );
    assert_eq!(*collected.lock().unwrap(), DuplicateScan::default());
}

/// 列挙中は「総量を算出中」（#1234）。分母が無いのに `Job` を名乗ると、速度推定が
/// 走査中の進捗を 1 サンプル分の転送量として読んで初速が跳ねる。
#[test]
fn progress_reports_calculating_while_enumerating() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (_, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));

    assert_eq!(
        seen.first().map(|i| i.byte_scope),
        Some(ByteProgressScope::Calculating),
        "列挙中は分母が無い: {seen:?}"
    );
    assert!(
        seen.iter().any(|i| i.byte_scope == ByteProgressScope::Job),
        "ハッシュ段では分母が判明する: {seen:?}"
    );
}

/// **進捗は総量まで届く。** 第 2 段で脱落したファイル（＝全体を読まなかったぶん）を記帳
/// しないと、バーが途中で止まったまま完了する。
#[test]
fn progress_reaches_the_total_even_when_candidates_drop_out_early() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let size = PARTIAL_HASH_BYTES as usize + 500;
    // 同じサイズの 4 件。2 件は先頭で脱落し、2 件は全体まで読んで一致する。
    let dup = vec![b'd'; size];
    let mut odd_a = vec![b'a'; size];
    odd_a[0] = b'1';
    let mut odd_b = vec![b'b'; size];
    odd_b[0] = b'2';
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "dup1.bin", &dup),
            place(&fs, "odd1.bin", &odd_a),
            place(&fs, "dup2.bin", &dup),
            place(&fs, "odd2.bin", &odd_b),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());
    assert_eq!(
        group_names(&collected.lock().unwrap()),
        vec![vec!["dup1.bin", "dup2.bin"]]
    );

    let byte_progress: Vec<&ProgressInfo> = seen
        .iter()
        .filter(|i| i.byte_scope == ByteProgressScope::Job)
        .collect();
    let last = byte_progress.last().expect("バイト進捗があるはず");
    assert_eq!(last.total_bytes, (size * 4) as u64, "候補 4 件のサイズ合計");
    assert_eq!(
        last.processed_bytes, last.total_bytes,
        "脱落した候補のぶんを記帳しないとバーが最後まで行かない"
    );
    assert_eq!(last.processed_items, 4);
    // **件数は群の切れ目を待たずに進む。** サイズ群が 1 つしか無い走査（ここがまさにそれ）で
    // 切れ目でしか数えないと、進捗ダイアログの件数バーは最後まで 0 の位置に張り付く。
    assert!(
        seen.iter()
            .any(|i| i.processed_items > 0 && i.processed_items < 4),
        "第 2 段の途中で件数が進んでいない: {:?}",
        seen.iter().map(|i| i.processed_items).collect::<Vec<_>>()
    );
    assert!(
        byte_progress
            .windows(2)
            .all(|w| w[0].processed_items <= w[1].processed_items),
        "件数は巻き戻ってはならない: {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_items)
            .collect::<Vec<_>>()
    );
    assert!(
        byte_progress
            .windows(2)
            .all(|w| w[0].processed_bytes <= w[1].processed_bytes),
        "割合は巻き戻ってはならない: {byte_progress:?}"
    );
    assert!(
        byte_progress
            .iter()
            .all(|i| i.processed_bytes <= i.total_bytes),
        "割合が 100% を超えてはならない: {byte_progress:?}"
    );
}

/// 一覧のサイズが実体より小さくても割合が壊れない（分子を総量で止める）。
#[test]
fn progress_stays_within_bounds_when_the_listed_size_is_stale() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 一覧では 10 バイトと言っているが実体は 100 バイト。両者とも同じサイズを名乗るので
    // 第 1 段は通り、実際に読む量が総量を上回る。
    for name in ["a.bin", "b.bin"] {
        fs.set_read_data(path(name), vec![b'x'; 100]);
    }
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("a.bin", 10, 0), file_item("b.bin", 10, 0)],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "進捗が総量を超えている: {seen:?}"
    );
}

/// 完了経路は `GenericNoRefresh`。**進捗ダイアログとキャンセルは使うが再列挙はしない**——
/// 走査は何も変えないので、再列挙しても新しい情報は 1 つも得られず、両ペインの選択状態が
/// 揺れてクラウド FS では不要な一覧 API を叩くだけになる（#643 と同じ判断）。
#[test]
fn completion_route_uses_the_progress_dialog_without_relisting() {
    assert_eq!(
        file_op::completion_route(file_op::FIND_DUPLICATES),
        file_op::CompletionRoute::GenericNoRefresh
    );
}
