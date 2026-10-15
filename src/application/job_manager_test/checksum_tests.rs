//! チェックサムファイルの作成ジョブと一括検証ジョブ（#1391）。
//!
//! 書式化・解析・ダイジェストそのものは `checksum_file` / `file_hash` のユニットテストが
//! 押さえている。ここは**ジョブとしての振る舞い**——書く前の衝突確認、1 件読めなければ何も
//! 書かないこと、キャンセル時の後始末、名前を一覧の照合で解決すること、同じファイルを 1 回
//! しか読まないこと——を見る。

use super::super::*;
use crate::application::checksum_file::{
    ChecksumCreateMode, ChecksumCreateOutcome, ChecksumFormat, ChecksumSourceProblem,
    ChecksumVerdict, ChecksumVerifyOutcome, MAX_CHECKSUM_FILE_BYTES, format_document,
};
use crate::application::file_hash::{HashAlgorithm, HashTarget, hash_stream};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::tests::mocks::{CallLog, MockFileSystem, MockReadOnlyFs};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const DIR: &str = "C:/work";

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("{DIR}/{name}"))
}

fn target(name: &str, size: u64) -> HashTarget {
    HashTarget {
        path: path(name),
        name: name.to_string(),
        size,
    }
}

fn file_item(dir: &str, name: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{dir}/{name}")),
        FileType::File,
        size,
        None,
        0,
    )
}

fn dir_item(dir: &str, name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{dir}/{name}")),
        FileType::Directory,
        0,
        None,
        0,
    )
}

/// `DIR` 直下にファイルを並べた模擬 FS（内容つき）。
fn mock_with_files(files: &[(&str, &[u8])]) -> Arc<MockFileSystem> {
    let fs = MockFileSystem::new(vec![DIR]);
    let mut items = Vec::new();
    for (name, data) in files {
        fs.set_read_data(path(name), data.to_vec());
        items.push(file_item(DIR, name, data.len() as u64));
    }
    fs.set_directory_listing(PathBuf::from(DIR), items);
    Arc::new(fs)
}

fn hex(algorithm: HashAlgorithm, data: &[u8]) -> String {
    let mut reader = std::io::Cursor::new(data.to_vec());
    hash_stream(&mut reader, &[algorithm], None, None, &|_| {})
        .unwrap()
        .get(algorithm)
        .unwrap()
        .to_string()
}

/// ジョブを単体で実行する。`on_progress` は進捗のたびに呼ばれる。
fn run_with(
    job: &dyn FileJob,
    token: &AtomicBool,
    on_progress: &(dyn Fn(&ProgressInfo) + Send + Sync),
) -> Result<(), AppError> {
    let record = |info: ProgressInfo| on_progress(&info);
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
}

fn run(job: &dyn FileJob) -> Result<(), AppError> {
    run_with(job, &AtomicBool::new(false), &|_| {})
}

fn create_job(
    fs: Arc<dyn FileSystem>,
    items: Vec<HashTarget>,
    format: ChecksumFormat,
    mode: ChecksumCreateMode,
) -> (CreateChecksumJob, Arc<Mutex<Option<ChecksumCreateOutcome>>>) {
    let outcome = Arc::new(Mutex::new(None));
    let job = CreateChecksumJob {
        items,
        fs,
        dest_dir: PathBuf::from(DIR),
        format,
        mode,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn verify_job(
    fs: Arc<dyn FileSystem>,
    sources: Vec<HashTarget>,
) -> (VerifyChecksumJob, Arc<Mutex<ChecksumVerifyOutcome>>) {
    let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
    let job = VerifyChecksumJob {
        sources,
        fs,
        base_dir: PathBuf::from(DIR),
        // テストは OS の言語版に依らない固定値で読む。
        ansi: crate::application::preview::TextEncoding::Windows1252,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn verdicts(outcome: &Arc<Mutex<ChecksumVerifyOutcome>>) -> Vec<ChecksumVerdict> {
    outcome
        .lock()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.verdict.clone())
        .collect()
}

fn open_reads(fs: &MockFileSystem, p: &PathBuf) -> usize {
    fs.get_calls()
        .iter()
        .filter(|c| matches!(c, CallLog::OpenRead(x) if x == p))
        .count()
}

/// 複数ファイルを 1 本へ。中身は `format_document` の期待値と完全一致（選択順）。
/// 落ちる条件: 行の順・書式・出力先・出力名のどれかが変わる。
#[test]
fn create_combined_writes_all_lines() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("b.bin", 5), target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: "out.sha256".to_string(),
        },
    );
    run(&job).expect("成功する");

    let expected = format_document(
        ChecksumFormat::Sha256,
        &[
            ("b.bin".to_string(), hex(HashAlgorithm::Sha256, b"hello")),
            ("a.txt".to_string(), hex(HashAlgorithm::Sha256, b"abc")),
        ],
    );
    let body = fs
        .get_write_data(&path("out.sha256"))
        .expect("書かれている");
    assert_eq!(String::from_utf8(body).unwrap(), expected);
    assert!(
        expected
            .contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *a.txt\n")
    );
    assert_eq!(
        outcome.lock().unwrap().as_ref().unwrap().written,
        vec![path("out.sha256")]
    );
}

/// ファイルごとに `<name>.<ext>` を 1 本ずつ。落ちる条件: 出力名の規則・1 行ずつの分離が崩れる。
#[test]
fn create_per_file_writes_one_file_each() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    run(&job).expect("成功する");

    let a = String::from_utf8(fs.get_write_data(&path("a.txt.md5")).unwrap()).unwrap();
    let b = String::from_utf8(fs.get_write_data(&path("b.bin.md5")).unwrap()).unwrap();
    assert_eq!(a, "900150983cd24fb0d6963f7d28e17f72 *a.txt\n");
    assert_eq!(b, format!("{} *b.bin\n", hex(HashAlgorithm::Md5, b"hello")));
    assert_eq!(
        outcome.lock().unwrap().as_ref().unwrap().written,
        vec![path("a.txt.md5"), path("b.bin.md5")]
    );
}

/// 出力名が既にあれば 1 バイトも書かず、ハッシュも計算しない（入力を開かない）。
/// 落ちる条件: 衝突確認が計算や書き出しの後ろへ回る。
#[test]
fn create_refuses_when_name_taken_without_writing() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("out.sha256", b"old")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: "out.sha256".to_string(),
        },
    );
    let err = run(&job).expect_err("衝突する");
    assert!(matches!(err, AppError::AlreadyExists(ref n) if n == "out.sha256"));

    assert!(
        fs.get_write_data(&path("out.sha256")).is_none(),
        "既存を書き換えない"
    );
    assert_eq!(open_reads(&fs, &path("a.txt")), 0, "ハッシュ前に止まる");
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..) | CallLog::CreateFile(..))),
        "何も作らない"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// 出力名の衝突は大文字小文字を畳んで見る（PerFile で `a.txt` と `A.TXT` は同じ出力名になる）。
#[test]
fn create_refuses_output_names_that_collide_with_each_other() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("A.TXT", b"abd")]);
    let (job, _) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("A.TXT", 3)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::AlreadyExists(_))));
    assert_eq!(open_reads(&fs, &path("a.txt")), 0);
}

/// 2 件目が読めなければ何も書かない（部分的なチェックサムファイルを作らない）。
#[test]
fn create_writes_nothing_when_a_source_is_unreadable() {
    // b.bin は一覧にあるが内容を持たない＝ open_read が失敗する。
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Sha1,
        ChecksumCreateMode::Combined {
            name: "out.sha1".to_string(),
        },
    );
    let err = run(&job).expect_err("読めない");
    assert!(matches!(err, AppError::Io(_)));
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..) | CallLog::CreateFile(..))),
        "何も書かない"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// PerFile で 1 本書いたあとキャンセルされたら、作った分を恒久削除で片付ける。
#[test]
fn create_cancel_removes_partial_outputs() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    let cancel = AtomicBool::new(false);
    // 1 本目（a.txt.md5）を書き終えた報告でキャンセルする。
    let on_progress = |info: &ProgressInfo| {
        if info.current_item_name == "a.txt.md5" {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let err = run_with(&job, &cancel, &on_progress).expect_err("キャンセルされる");
    assert!(matches!(err, AppError::OperationCancelled));

    let deleted: Vec<Vec<PathBuf>> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(paths) => Some(paths),
            _ => None,
        })
        .collect();
    assert_eq!(
        deleted,
        vec![vec![path("a.txt.md5")]],
        "作った 1 本だけを片付ける"
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if *p == path("b.bin.md5"))),
        "キャンセル後は 2 本目を作らない"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// 空きを確かめた後（ハッシュ計算の間）に同名が現れても、そのファイルを切り詰めたり消したり
/// しない。出力は `create_file` で実体を確保してから書くので、確保に失敗した時点で止まる。
#[test]
fn create_does_not_touch_an_output_that_appeared_after_the_check() {
    // 1 本目は作れるが、2 本目は確認（一覧）の後に誰かが作った。一覧には載らず、実体だけある
    // ——モックの `create_file` は排他的な作成の宣言どおり `AlreadyExists` を返す。
    let mut inner = MockFileSystem::new(vec![DIR]);
    inner.existing_paths.push(path("b.bin.md5"));
    let mut items = Vec::new();
    for (name, data) in [("a.txt", &b"abc"[..]), ("b.bin", &b"hello"[..])] {
        inner.set_read_data(path(name), data.to_vec());
        items.push(file_item(DIR, name, data.len() as u64));
    }
    inner.set_directory_listing(PathBuf::from(DIR), items);
    let fs = Arc::new(inner);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("2 本目を確保できずに失敗する");
    assert!(
        matches!(err, AppError::AlreadyExists(ref n) if n == "b.bin.md5"),
        "{err:?}"
    );
    let calls = fs.get_calls();
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if *p == path("b.bin.md5"))),
        "確保できなかった出力へ書いてはならない: {calls:?}"
    );
    let deleted: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(paths) => Some(paths.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        deleted,
        vec![path("a.txt.md5")],
        "後始末は自分が作った 1 本目だけ（現れた 2 本目は消さない）"
    );
    assert!(outcome.lock().unwrap().is_none());
}

#[test]
fn create_requires_writable_fs() {
    let inner = MockFileSystem::new(vec![DIR]);
    inner.set_read_data(path("a.txt"), b"abc".to_vec());
    let fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(inner));
    let (job, _) = create_job(
        fs,
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::Unsupported)));
}

/// SFV で `;` から始まる名前は、検証でコメントとして読み飛ばされて黙って抜け落ちるので、
/// 書く前に断る（読みも書きもしない）。GNU 形式なら同じ名前でも書ける。
#[test]
fn create_refuses_sfv_names_that_would_read_as_comments() {
    let fs = mock_with_files(&[(";readme.txt", b"abc")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target(";readme.txt", 3)],
        ChecksumFormat::Sfv,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("SFV では書けない");
    assert!(
        matches!(err, AppError::InvalidFileName(ref n) if n == ";readme.txt"),
        "{err:?}"
    );
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
        )),
        "読みも作りもしない"
    );
    assert!(outcome.lock().unwrap().is_none());

    // 対照: SHA-256（GNU 形式）なら同じ名前で書け、検証で一致する。
    let (job, _) = create_job(
        fs.clone(),
        vec![target(";readme.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    run(&job).unwrap();
}

/// SFV で `\`・改行・末尾の空白を含む名前は、書いても自分で検証できない（`\` は区切り、改行は
/// 行の切れ目、末尾の空白は解析で削れる）ので、書く前に断る。これらの名前は GNU 形式なら書ける。
/// これらの名前はローカルには（末尾の全角空白を除き）付かず、リモート FS への作成（#2627）で届く。
#[test]
fn create_refuses_sfv_names_with_backslash_newline_or_trailing_space() {
    for name in ["a\\b.txt", "a\nb.txt", "a.txt ", "a.txt\u{3000}"] {
        let fs = mock_with_files(&[(name, b"abc")]);
        let (job, outcome) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            ChecksumFormat::Sfv,
            ChecksumCreateMode::Combined {
                name: "out.sfv".to_string(),
            },
        );
        let err = run(&job).expect_err("SFV では書けない");
        assert!(
            matches!(err, AppError::InvalidFileName(ref n) if n == name),
            "{name:?}: {err:?}"
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
            )),
            "{name:?}: 読みも作りもしない"
        );
        assert!(outcome.lock().unwrap().is_none(), "{name:?}");

        // 対照: SHA-256（GNU 形式）なら同じ名前で書ける。
        let (job, _) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            ChecksumFormat::Sha256,
            ChecksumCreateMode::Combined {
                name: "out.sha256".to_string(),
            },
        );
        run(&job).unwrap_or_else(|e| panic!("{name:?}: {e:?}"));
    }
}

/// 名前に `/` を含むファイル（Google Drive では付けられる）は、どの形式にもエスケープが無く、検証で
/// 区切りとして割られて戻らないので、4 形式すべてで書く前に断る。
#[test]
fn create_refuses_names_with_a_slash_in_every_format() {
    let name = "a/b.txt";
    for format in ChecksumFormat::ALL {
        let fs = mock_with_files(&[(name, b"abc")]);
        let out = format!("out.{}", format.extension());
        let (job, outcome) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            format,
            ChecksumCreateMode::Combined { name: out },
        );
        let err = run(&job).expect_err("`/` はどの形式でも書けない");
        assert!(
            matches!(err, AppError::InvalidFileName(ref n) if n == name),
            "{format:?}: {err:?}"
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
            )),
            "{format:?}: 読みも作りもしない"
        );
        assert!(outcome.lock().unwrap().is_none(), "{format:?}");
    }
    // ファイルごとに作るときも、出力名（`a/b.txt.sha256`）でなく入力名で断る。
    let fs = mock_with_files(&[(name, b"abc")]);
    let (job, _) = create_job(
        fs.clone(),
        vec![target(name, 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("ファイルごとでも書けない");
    assert!(
        matches!(err, AppError::InvalidFileName(ref n) if n == name),
        "{err:?}"
    );
}

/// 排他的な新規作成を保証できない FS（SFTP / FTP / WebDAV / S3 / クラウド相当）では始めない。
/// そこでの `create_file` は既存を上書きするので、計算中に現れた同名を壊し、後始末で消しうる。
#[test]
fn create_refuses_a_fs_without_exclusive_create() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    fs.set_exclusive_create_support(false);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::Unsupported)));
    let calls = fs.get_calls();
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
        )),
        "読みも作りもしない: {calls:?}"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// 出力名は出力先直下の 1 セグメントでなければならない。
#[test]
fn create_rejects_path_like_combined_name() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, _) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: r"..\x.sha256".to_string(),
        },
    );
    let err = run(&job).expect_err("拒否される");
    assert!(matches!(err, AppError::InvalidFileName(ref n) if n == r"..\x.sha256"));
    assert_eq!(open_reads(&fs, &path("a.txt")), 0);
}

fn sums_line(algorithm: HashAlgorithm, data: &[u8], name: &str) -> String {
    format!("{} *{name}\n", hex(algorithm, data))
}

/// 一致・不一致・欠落・読めない・基準の外、がそれぞれの判定になる。
#[test]
fn verify_reports_match_mismatch_missing_unreadable_unresolvable() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "ok.txt"),
        sums_line(HashAlgorithm::Sha256, b"something else", "bad.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "gone.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "locked.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "../x"),
    ]
    .concat();
    let fs = mock_with_files(&[
        ("ok.txt", b"abc"),
        ("bad.txt", b"abc"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    // locked.txt は一覧にあるが内容を持たない＝読めない。
    let mut listing = vec![
        file_item(DIR, "ok.txt", 3),
        file_item(DIR, "bad.txt", 3),
        file_item(DIR, "sums.sha256", sums.len() as u64),
    ];
    listing.push(file_item(DIR, "locked.txt", 3));
    fs.set_directory_listing(PathBuf::from(DIR), listing);

    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).expect("成功する");

    let v = verdicts(&outcome);
    assert_eq!(v.len(), 5);
    assert_eq!(v[0], ChecksumVerdict::Match);
    assert_eq!(v[1], ChecksumVerdict::Mismatch);
    assert_eq!(v[2], ChecksumVerdict::Missing);
    assert!(matches!(v[3], ChecksumVerdict::Unreadable(_)), "{:?}", v[3]);
    assert_eq!(v[4], ChecksumVerdict::Unresolvable);
    let rows = outcome.lock().unwrap().rows.clone();
    assert_eq!(rows[2].line_no, 3);
    assert_eq!(rows[2].raw_path, "gone.txt");
    let sources = outcome.lock().unwrap().sources.clone();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].entries, 5);
    assert_eq!(sources[0].problem, None);
}

/// 名前は一覧の名前キー照合で解決する（大文字小文字を畳む）。
#[test]
fn verify_resolves_names_by_listing_case_insensitively() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "A.TXT");
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// サブフォルダーの行は `/` でも `\` でも降りて解決できる。
#[test]
fn verify_resolves_subdirectory_entries() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "sub/c.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", r"sub\c.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "c.txt/x"),
        sums_line(HashAlgorithm::Sha256, b"abc", "sub"),
    ]
    .concat();
    let fs = mock_with_files(&[("sums.sha256", sums.as_bytes())]);
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            dir_item(DIR, "sub"),
            file_item(DIR, "c.txt", 3),
            file_item(DIR, "sums.sha256", sums.len() as u64),
        ],
    );
    fs.set_read_data(PathBuf::from("C:/work/sub/c.txt"), b"abc".to_vec());
    fs.set_directory_listing(
        PathBuf::from("C:/work/sub"),
        vec![file_item("C:/work/sub", "c.txt", 3)],
    );
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![
            ChecksumVerdict::Match,
            ChecksumVerdict::Match,
            ChecksumVerdict::Missing,
            ChecksumVerdict::Missing,
        ],
        "途中がファイル・最後がフォルダーは欠落"
    );
    let listed = fs
        .get_calls()
        .iter()
        .filter(|c| matches!(c, CallLog::ListDirectory(p) if p.as_path() == std::path::Path::new("C:/work/sub")))
        .count();
    assert_eq!(listed, 1, "同じフォルダーの一覧は 1 回だけ");
}

/// 同じファイルを複数アルゴリズムの行で参照しても、読むのは 1 回。
#[test]
fn verify_hashes_a_shared_file_once() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Md5, b"abc", "a.txt"),
    ]
    .concat();
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.txt", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.txt", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![ChecksumVerdict::Match, ChecksumVerdict::Match]
    );
    assert_eq!(open_reads(&fs, &path("a.txt")), 1);
}

/// 読める行が無いチェックサムファイルは「不一致」ではなく NoEntries（壊れた行は別に数える）。
#[test]
fn verify_unparseable_checksum_file_reports_no_entries_not_mismatch() {
    let sums = "garbage\nmore garbage\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    let out = outcome.lock().unwrap();
    assert!(out.rows.is_empty());
    assert_eq!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::NoEntries)
    );
    assert_eq!(out.sources[0].entries, 0);
    assert!(out.sources[0].unreadable_lines > 0);
}

/// 拡張子 `.sfv`（大文字小文字無視）なら CRC32 の行として読む。
#[test]
fn verify_sfv_by_extension() {
    let sums = "; comment\na.txt 352441C2\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("X.SFV", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("X.SFV", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
    assert_eq!(
        outcome.lock().unwrap().rows[0].algorithm,
        HashAlgorithm::Crc32
    );
}

/// 拡張子が `.sfv` でなくても、GNU / BSD として読めず SFV としてなら読めれば SFV とみなす
/// （作成ダイアログの名前欄は自由入力で、SFV を `checksums.txt` の名前で書き出せる）。
#[test]
fn verify_sfv_content_without_the_sfv_extension() {
    let sums = "; comment\na.txt 352441C2\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("checksums.txt", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("checksums.txt", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// 同じ名前キーの項目が複数あるとき（大文字小文字だけ違う 2 件）は、書かれた名前と完全に
/// 一致する方を読む。先頭を取る作りに戻ると、別の実体を照合して不一致と言う。
#[test]
fn verify_prefers_the_exact_name_among_same_key_candidates() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    // 一覧の先頭に `A.txt`（中身が違う）を置く。
    let fs = mock_with_files(&[
        ("A.txt", b"other"),
        ("a.txt", b"abc"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
    assert_eq!(open_reads(&fs, &path("a.txt")), 1);
    assert_eq!(open_reads(&fs, &path("A.txt")), 0, "名前の違う方は読まない");
}

/// ハッシュの途中で止めたら `OperationCancelled` で抜け、結果を書かない（UI は `is_ok()` で
/// 結果ダイアログを出すかを決めるが、受け皿が空である契約も守る）。
#[test]
fn verify_cancelled_while_hashing_writes_no_outcome() {
    let sums = format!(
        "{}{}",
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Sha256, b"hello", "b.txt")
    );
    let fs = mock_with_files(&[
        ("a.txt", b"abc"),
        ("b.txt", b"hello"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    let cancel = AtomicBool::new(false);
    // 1 本目のハッシュに入った報告で止める。
    let on_progress = |info: &ProgressInfo| {
        if info.current_item_name == "a.txt" {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let err = run_with(&job, &cancel, &on_progress).expect_err("キャンセルされる");
    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(*outcome.lock().unwrap(), ChecksumVerifyOutcome::default());
    assert_eq!(open_reads(&fs, &path("b.txt")), 0, "止めた後は次を読まない");
}

/// 解決の前に止められていれば、チェックサムファイルすら開かない。
#[test]
fn verify_cancelled_before_resolution_reads_nothing() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    let err = run_with(&job, &AtomicBool::new(true), &|_| {}).expect_err("キャンセルされる");
    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(*outcome.lock().unwrap(), ChecksumVerifyOutcome::default());
    assert_eq!(open_reads(&fs, &path("sums.sha256")), 0);
}

/// 完全に同じ名前の項目が 2 件ある（Google Drive は並べられる）と、どちらを照合するか決められない。
/// 先頭を取ると無関係な実体で一致・不一致を言うので、照合せずに `Ambiguous` にする。
#[test]
fn verify_does_not_pick_one_of_several_exactly_named_items() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = MockFileSystem::new(vec![DIR]);
    // 同じ名前・別 ID の 2 件（パスは id の代わり）。
    let first = PathBuf::from(format!("{DIR}/id-1"));
    let second = PathBuf::from(format!("{DIR}/id-2"));
    fs.set_read_data(first.clone(), b"abc".to_vec());
    fs.set_read_data(second.clone(), b"other".to_vec());
    fs.set_read_data(path("sums.sha256"), sums.as_bytes().to_vec());
    let named = |p: &PathBuf, size| {
        FileItem::new(
            "a.txt".to_string(),
            p.clone(),
            FileType::File,
            size,
            None,
            0,
        )
    };
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            named(&first, 3),
            named(&second, 5),
            file_item(DIR, "sums.sha256", sums.len() as u64),
        ],
    );
    let fs = Arc::new(fs);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Ambiguous]);
    assert_eq!(open_reads(&fs, &first), 0, "どちらも読まない");
    assert_eq!(open_reads(&fs, &second), 0, "どちらも読まない");
}

/// 名前に `\` を含むファイル（Google Drive / SFTP では付けられる）を SHA-256 でまとめて作り、
/// そのまま検証すると一致する。作成側は GNU のエスケープを付け、検証側はそれを区切りと読まない。
#[test]
fn verify_round_trips_a_name_containing_a_backslash() {
    let name = "a\\b.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-backslash"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    assert!(
        document.starts_with('\\'),
        "GNU のエスケープ付きで書かれる: {document}"
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// 2 文字目が `:` の名前（SFTP などでは付けられる）を SHA-256 でまとめて作り、そのまま検証すると
/// 一致する。ドライブ指定（`C:\`・`C:/`）と取り違えて「場所を解決できません」にしない。
#[test]
fn verify_round_trips_a_name_with_a_colon_second() {
    let name = "x:y.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-colon"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// 名前の末尾が CR のファイル（SFTP / Google Drive では付けられる）を SHA-256 で作り、そのまま
/// 検証すると一致する（#2645）。CR を生のまま書くと、解析が CRLF の行末として名前の CR を落とし
/// 「見つかりません」になる。
#[test]
fn verify_round_trips_a_name_ending_in_cr() {
    let name = "a.txt\r";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-cr"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    assert!(
        document.starts_with('\\') && !document.contains('\r'),
        "CR は行頭 `\\` 付きの `\\r` で書かれる: {document:?}"
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// `sha256sum --tag` が名前に `\` を含むファイルに書く行（`\SHA256 (a\\b.txt) = …`、
/// coreutils 8.32 で実測した形）を読み、名前の `\` を区切りと読まずに照合して一致する。
#[test]
fn verify_reads_an_escaped_bsd_tagged_line() {
    let name = "a\\b.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-backslash"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format!(
        "\\SHA256 (a\\\\b.txt) = {}\n",
        hex(HashAlgorithm::Sha256, b"abc")
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// 上限を超えるチェックサムファイルは読まずに TooLarge（他の source は続ける）。
#[test]
fn verify_too_large_checksum_file() {
    let big = vec![b'0'; MAX_CHECKSUM_FILE_BYTES as usize + 1];
    let ok = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = mock_with_files(&[
        ("a.txt", b"abc"),
        ("big.sha256", &big),
        ("ok.sha256", ok.as_bytes()),
    ]);
    let (job, outcome) = verify_job(
        fs,
        vec![
            target("big.sha256", big.len() as u64),
            target("ok.sha256", ok.len() as u64),
        ],
    );
    run(&job).unwrap();
    let out = outcome.lock().unwrap();
    assert_eq!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::TooLarge)
    );
    assert_eq!(out.sources[1].problem, None);
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0].source_name, "ok.sha256");
    assert_eq!(out.rows[0].verdict, ChecksumVerdict::Match);
}

/// チェックサムファイル自体が開けないときは ReadFailed（ジョブは失敗しない）。
#[test]
fn verify_unreadable_checksum_file_is_reported_not_raised() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, outcome) = verify_job(fs, vec![target("missing.sha256", 10)]);
    run(&job).expect("失敗にしない");
    let out = outcome.lock().unwrap();
    assert!(matches!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::ReadFailed(_))
    ));
}

/// 作成ジョブの出力を検証ジョブに通すと全件一致する（書式と解析が噛み合っている）。
#[test]
fn create_then_verify_round_trip() {
    for format in ChecksumFormat::ALL {
        let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello world")]);
        let name = format!("out.{}", format.extension());
        let (create, _) = create_job(
            fs.clone(),
            vec![target("a.txt", 3), target("b.bin", 11)],
            format,
            ChecksumCreateMode::Combined { name: name.clone() },
        );
        run(&create).unwrap();

        // 書かれた内容を読み返せる実体としてモックへ載せ直す。
        let body = fs.get_write_data(&path(&name)).unwrap();
        fs.set_read_data(path(&name), body.clone());
        fs.set_directory_listing(
            PathBuf::from(DIR),
            vec![
                file_item(DIR, "a.txt", 3),
                file_item(DIR, "b.bin", 11),
                file_item(DIR, &name, body.len() as u64),
            ],
        );

        let (verify, outcome) = verify_job(fs, vec![target(&name, body.len() as u64)]);
        run(&verify).unwrap();
        assert_eq!(
            verdicts(&outcome),
            vec![ChecksumVerdict::Match, ChecksumVerdict::Match],
            "{format:?}"
        );
    }
}

/// 途中・末尾がリンクの行は辿らずに「場所を解決できません」（#2634）。リンクは字面が素直でも
/// 基準のフォルダーの外を指しうる。中身を透過的に読める reparse（重複除去）は実体として読む。
///
/// 落ちる条件: リンクの判定を外す（全部 Match）／属性だけで判定する（SFTP 型の `Symlink` +
/// 属性 0 が Match）／透過 tag まで弾く（`dedup.txt` が Unresolvable）。
#[test]
fn verify_does_not_follow_links_inside_the_base() {
    const REPARSE: u32 = 0x400;
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "link/x.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "link.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "sftp_link.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "dedup.txt"),
    ]
    .concat();
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let item = |name: &str, file_type: FileType, attributes: u32, tag: u32| {
        FileItem::new(name.to_string(), path(name), file_type, 3, None, attributes)
            .with_reparse_tag(tag)
    };
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            file_item(DIR, "a.txt", 3),
            file_item(DIR, "sums.sha256", sums.len() as u64),
            // ローカルのジャンクションは `Directory` + reparse 属性で列挙される。
            item("link", FileType::Directory, REPARSE | 0x10, 0xA000_0003),
            item("link.txt", FileType::Symlink, REPARSE | 0x20, 0xA000_000C),
            // SFTP / FTP のリンクは `Symlink` + 属性 0。
            item("sftp_link.txt", FileType::Symlink, 0, 0),
            item("dedup.txt", FileType::File, REPARSE | 0x20, 0x8000_0013),
        ],
    );
    // 辿れば一致してしまう中身を置いておく。
    fs.set_directory_listing(
        PathBuf::from("C:/work/link"),
        vec![file_item("C:/work/link", "x.txt", 3)],
    );
    for p in [
        "C:/work/link/x.txt",
        "C:/work/link.txt",
        "C:/work/sftp_link.txt",
        "C:/work/dedup.txt",
    ] {
        fs.set_read_data(PathBuf::from(p), b"abc".to_vec());
    }

    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![
            ChecksumVerdict::Match,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Match,
        ]
    );
    let listed_link = fs.get_calls().iter().any(|c| {
        matches!(c, CallLog::ListDirectory(p) if p.as_path() == std::path::Path::new("C:/work/link"))
    });
    assert!(!listed_link, "リンクのフォルダーへ降りない");
    for p in [
        "C:/work/link/x.txt",
        "C:/work/link.txt",
        "C:/work/sftp_link.txt",
    ] {
        assert_eq!(open_reads(&fs, &PathBuf::from(p)), 0, "{p} を読まない");
    }
}

/// 本物のローカル FS で、ジャンクション（と、作れる環境ならファイルのシンボリックリンク）の
/// 先にある基準の外のファイルを読まない（#2634）。モックの属性ではなく、列挙が実際にリンクを
/// そう返すかまで含めて確かめる。
///
/// 落ちる条件: ローカルの一覧がリンクを返す形に対してガードが効かない（`j/a.txt` が Match）。
#[test]
fn verify_does_not_follow_a_real_junction_or_symlink() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::links::{make_junction, try_file_symlink};

    let tmp = tempfile::TempDir::new().unwrap();
    let base = tmp.path().join("base");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&base).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("a.txt"), b"abc").unwrap();
    std::fs::write(base.join("own.txt"), b"abc").unwrap();
    make_junction(&base.join("j"), &outside);
    let has_symlink = try_file_symlink(&base.join("s.txt"), &outside.join("a.txt"));

    let mut lines = vec![
        sums_line(HashAlgorithm::Sha256, b"abc", "own.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "j/a.txt"),
    ];
    if has_symlink {
        lines.push(sums_line(HashAlgorithm::Sha256, b"abc", "s.txt"));
    }
    let sums = lines.concat();
    std::fs::write(base.join("sums.sha256"), sums.as_bytes()).unwrap();

    let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
    let job = VerifyChecksumJob {
        sources: vec![HashTarget {
            path: base.join("sums.sha256"),
            name: "sums.sha256".to_string(),
            size: sums.len() as u64,
        }],
        fs: Arc::new(LocalFileSystem::new()),
        base_dir: base.clone(),
        ansi: crate::application::preview::TextEncoding::Windows1252,
        outcome: outcome.clone(),
    };
    run(&job).unwrap();

    let mut expected = vec![ChecksumVerdict::Match, ChecksumVerdict::Unresolvable];
    if has_symlink {
        expected.push(ChecksumVerdict::Unresolvable);
    }
    assert_eq!(verdicts(&outcome), expected);
}
