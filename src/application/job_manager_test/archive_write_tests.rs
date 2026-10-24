//! 書庫（ZIP）への転送（#1477）——`cross_fs_copy_items` / `MoveJob` と実 `ArchiveFileSystem` をつなぐ。
//!
//! 書庫は 1 回の書き換えでしか変えられない。転送ジョブが書き込みバッチで挟むことで、何件運んでも
//! 書き換えが 1 回に収まること、失敗したら書庫が変わらないことを守る。

use super::super::{FileJob, JobContext, MoveJob, TransferSource, cross_fs_copy_items};
use crate::domain::archive_provider::ArchiveProvider;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::zip_edit::tests::replace_count;
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::mocks::FixedChoiceDelegate;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, content) in entries {
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file(*name, options).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap();
}

fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut all: Vec<(String, Vec<u8>)> = (0..archive.len())
        .map(|i| {
            let mut f = archive.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            (f.name().unwrap().to_string(), data)
        })
        .collect();
    all.sort();
    all
}

fn archive_fs(zip: &Path) -> Arc<ArchiveFileSystem> {
    Arc::new(ArchiveFileSystem::new(
        zip.to_path_buf(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    ))
}

fn write_local(path: &Path, content: &[u8], modified: Option<SystemTime>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    if let Some(t) = modified {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
}

type CopyRun = (
    Vec<super::super::ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
);

fn copy_into_archive(srcs: Vec<PathBuf>, dest: &Arc<ArchiveFileSystem>) -> CopyRun {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::new(),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        true,
        None,
        None,
    )
}

#[test]
fn copy_into_zip_rewrites_the_archive_once() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("dest.zip");
    make_zip(&zip, &[("keep.txt", b"keep")]);

    // 出所の更新日時（DOS の 2 秒精度に収まる偶数秒）。
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let src = dir.path().join("src");
    for (name, body) in [("a.txt", "AAA"), ("b.txt", "BBB"), ("c.txt", "CCC")] {
        write_local(&src.join(name), body.as_bytes(), Some(stamp));
    }
    write_local(&src.join("sub").join("s1.txt"), b"S1", Some(stamp));
    write_local(&src.join("sub").join("s2.txt"), b"S2", Some(stamp));

    let dest = archive_fs(&zip);
    let (outcomes, _, result) = copy_into_archive(
        vec![
            src.join("a.txt"),
            src.join("b.txt"),
            src.join("c.txt"),
            src.join("sub"),
        ],
        &dest,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(outcomes.len(), 4);
    assert_eq!(replace_count(&zip), 1, "項目ごとに書き直していたら落ちる");

    let all = read_all(&zip);
    for (name, body) in [
        ("keep.txt", "keep"),
        ("a.txt", "AAA"),
        ("b.txt", "BBB"),
        ("c.txt", "CCC"),
        ("sub/s1.txt", "S1"),
        ("sub/s2.txt", "S2"),
    ] {
        assert!(
            all.contains(&(name.to_string(), body.as_bytes().to_vec())),
            "{name} が無い: {:?}",
            all.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
    }

    // 更新日時は出所と一致する（DOS 日時は 2 秒精度・現地壁時計）。
    let entries = ZipArchiveProvider::with_code_page(932)
        .list_entries(&zip, None)
        .unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "sub/s1.txt", "sub/s2.txt"] {
        let got = entries
            .iter()
            .find(|e| e.path == name)
            .unwrap_or_else(|| panic!("{name}"))
            .last_modified
            .unwrap();
        let diff = got
            .duration_since(stamp)
            .unwrap_or_else(|e| e.duration())
            .as_secs();
        assert!(diff <= 2, "{name}: 出所と {diff} 秒ずれている");
    }
}

#[test]
fn overwriting_an_existing_entry_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("dest.zip");
    make_zip(&zip, &[("a.txt", b"old"), ("z.txt", b"z")]);
    let src = dir.path().join("src");
    write_local(&src.join("a.txt"), b"new content", None);

    let dest = archive_fs(&zip);
    let (_, _, result) = copy_into_archive(vec![src.join("a.txt")], &dest);
    assert!(result.is_ok(), "{result:?}");

    let all = read_all(&zip);
    assert_eq!(all.iter().filter(|(n, _)| n == "a.txt").count(), 1);
    assert!(all.contains(&("a.txt".to_string(), b"new content".to_vec())));
    assert!(all.contains(&("z.txt".to_string(), b"z".to_vec())));
}

#[test]
fn an_encrypted_zip_refuses_the_batch_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("enc.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pw");
        writer.start_file("x.txt", options).unwrap();
        writer.write_all(b"secret").unwrap();
        writer.finish().unwrap();
    }
    let before = std::fs::read(&zip).unwrap();
    let src = dir.path().join("src");
    write_local(&src.join("a.txt"), b"AAA", None);

    let dest = archive_fs(&zip);
    // begin 自体が断る。
    let w = dest.as_writable().unwrap();
    match w.begin_write_batch() {
        Err(AppError::ArchiveError(detail)) => {
            assert_eq!(
                detail,
                ErrorDetail::key("error-detail-archive-write-encrypted")
            );
        }
        other => panic!("暗号化書庫を断る Err を期待: {other:?}"),
    }

    let (outcomes, unfinished, result) = copy_into_archive(vec![src.join("a.txt")], &dest);
    assert!(
        matches!(result, Err(AppError::ArchiveError(_))),
        "{result:?}"
    );
    assert!(outcomes.is_empty());
    assert!(unfinished.is_empty());
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert_eq!(replace_count(&zip), 0);
}

#[test]
fn move_from_zip_to_local_deletes_the_entries_from_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("src.zip");
    make_zip(
        &zip,
        &[("a.txt", b"AAA"), ("b.txt", b"BBB"), ("c.txt", b"CCC")],
    );
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let job = MoveJob {
        items: ["a.txt", "b.txt"]
            .iter()
            .map(|n| TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: PathBuf::from(n),
                name: n.to_string(),
                fs: src_fs.clone(),
                rel_dir: Vec::new(),
            })
            .collect(),
        dest: out.clone(),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).unwrap();

    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"AAA");
    assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"BBB");
    assert_eq!(
        read_all(&zip),
        vec![("c.txt".to_string(), b"CCC".to_vec())],
        "移動した分が書庫から消えていない"
    );
}

/// `MoveJob` を 1 回走らせて結果を返す（出所 FS・宛先 FS・宛先ディレクトリを指定する）。
fn run_move(
    items: Vec<(PathBuf, Arc<dyn FileSystem>)>,
    dest: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    let job = MoveJob {
        items: items
            .into_iter()
            .map(|(path, fs)| TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path,
                fs,
                rel_dir: Vec::new(),
            })
            .collect(),
        dest,
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// 書庫自身（またはそれを含むフォルダー）をその書庫の中へ移すと、書庫を commit した後に物理
/// 書庫が消える。何も書かずに断り、書庫が無傷で残ること。
#[test]
fn move_of_the_archive_itself_into_it_is_refused_and_the_archive_survives() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let zip = work.join("a.zip");
    make_zip(&zip, &[("x.txt", b"XXX")]);
    let before = std::fs::read(&zip).unwrap();

    let local: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    for src in [zip.clone(), work.clone()] {
        let dest_fs: Arc<dyn FileSystem> = archive_fs(&zip);
        let result = run_move(vec![(src.clone(), local.clone())], PathBuf::new(), dest_fs);
        assert!(
            matches!(
                &result,
                Err(AppError::ArchiveError(detail))
                    if *detail == ErrorDetail::key("error-detail-archive-move-into-itself")
            ),
            "{}: {result:?}",
            src.display()
        );
        assert!(zip.exists(), "{}: 物理書庫が消えた", src.display());
        assert_eq!(std::fs::read(&zip).unwrap(), before);
    }
    assert_eq!(replace_count(&zip), 0);
}

/// 同じ zip を 2 つのインスタンスで開き（両ペイン）、ルートの `a.txt` を同じルートへ移す。
/// 自分自身を書いた後に出所として消すと唯一のエントリが消える。断って中身ごと残ること。
#[test]
fn self_move_across_two_instances_of_the_same_archive_keeps_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    make_zip(&zip, &[("a.txt", b"AAA"), ("b.txt", b"BBB")]);
    let before = std::fs::read(&zip).unwrap();

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let dest_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let result = run_move(
        vec![(PathBuf::from("a.txt"), src_fs)],
        PathBuf::new(),
        dest_fs,
    );
    assert!(
        matches!(
            &result,
            Err(AppError::ArchiveError(detail))
                if *detail == ErrorDetail::key("error-detail-move-onto-itself")
        ),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert_eq!(
        read_all(&zip),
        vec![
            ("a.txt".to_string(), b"AAA".to_vec()),
            ("b.txt".to_string(), b"BBB".to_vec())
        ]
    );
}
