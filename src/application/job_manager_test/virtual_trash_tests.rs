//! 仮想ごみ箱（#1434）の退避と復元。
//!
//! 出所は「ごみ箱の無い保存先」を模したモック（`set_virtual_trash_support(true)`）、退避先は
//! 一時ディレクトリの実ローカル FS。退避先を実物にするのは、器・マニフェスト・掃除が実際に
//! ディスクへ何を残すかを測りたいから（モックの書き込み記録では「消えたか」が見えない）。

use super::super::jobs::{DeleteJob, FileJob, JobContext};
use super::super::virtual_trash_jobs::RestoreVirtualTrashJob;
use crate::application::job_manager::TransferUndoInfo;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo, TransferSource};
use crate::domain::job_ui::OverwriteChoice;
use crate::domain::virtual_trash::{MANIFEST_FILE, Manifest, VirtualTrashPolicy, entry_name};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// ジョブを実行し、結果と実績を返す。
fn run(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    // 退避先の片付け（ローカル FS の恒久削除）は IFileOperation を通るので COM が要る。本番の
    // ジョブスレッドは初期化済み。
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let info = ctx.transfer_undo.borrow_mut().take();
    (res, info)
}

/// ごみ箱の無い保存先を模したモック。`/r/a.txt`（"hello"）と `/r/d/b.txt`（"bb"）を持つ。
fn remote() -> (Arc<MockFileSystem>, Arc<dyn FileSystem>) {
    let mock = MockFileSystem::new(vec![]);
    mock.set_virtual_trash_support(true);
    mock.set_read_data(PathBuf::from("/r/a.txt"), b"hello".to_vec());
    mock.mark_as_dir(PathBuf::from("/r/d"));
    mock.set_directory_listing(
        PathBuf::from("/r/d"),
        vec![FileItem::new(
            "b.txt".into(),
            PathBuf::from("/r/d/b.txt"),
            FileType::File,
            2,
            None,
            0,
        )],
    );
    mock.set_read_data(PathBuf::from("/r/d/b.txt"), b"bb".to_vec());
    let mock = Arc::new(mock);
    let fs: Arc<dyn FileSystem> = mock.clone();
    (mock, fs)
}

fn policy(root: &Path, max_bytes: u64) -> VirtualTrashPolicy {
    VirtualTrashPolicy {
        root: root.to_path_buf(),
        local_fs: Arc::new(LocalFileSystem::new()),
        retention_days: 7,
        max_bytes,
        verify: false,
    }
}

fn delete_job(
    fs: &Arc<dyn FileSystem>,
    paths: &[&str],
    permanent: bool,
    policy: Option<VirtualTrashPolicy>,
) -> DeleteJob {
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    DeleteJob {
        items: TransferSource::all_from(paths, Vec::new(), fs),
        hwnd: None,
        permanent,
        virtual_trash: policy,
    }
}

/// 退避フォルダー直下の退避単位（マニフェストを持つフォルダー）。
fn entries(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn deletes(mock: &MockFileSystem) -> Vec<Vec<PathBuf>> {
    mock.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// 対象の項目は退避単位の下へ中身ごと運ばれ、出所から消え、実績に `(元, 退避先)` で載る。
/// 退避先に実体が無い・出所が残る・実績が空、のいずれでも落ちる。
#[test]
fn delete_job_moves_eligible_items_into_trash_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("退避は成功する");
    let info = info.expect("削除は実績を書く");

    let es = entries(&root);
    assert_eq!(es.len(), 1, "退避単位は 1 回の削除で 1 つ");
    let entry = &es[0];
    assert_eq!(
        std::fs::read(entry.join("0").join("a.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        std::fs::read(entry.join("0").join("d").join("b.txt")).unwrap(),
        b"bb"
    );
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(entry.join(MANIFEST_FILE)).unwrap()).unwrap();
    let originals: Vec<&str> = manifest.items.iter().map(|i| i.original.as_str()).collect();
    assert_eq!(originals, vec!["/r/a.txt", "/r/d"]);

    assert_eq!(
        deletes(&mock),
        vec![vec![PathBuf::from("/r/a.txt"), PathBuf::from("/r/d")]],
        "出所は移動の後段で 1 回だけ消される"
    );
    let srcs: Vec<&Path> = info
        .virtual_trashed
        .iter()
        .map(|(s, _)| s.as_path())
        .collect();
    assert_eq!(srcs, vec![Path::new("/r/a.txt"), Path::new("/r/d")]);
    assert!(
        info.virtual_trashed.iter().all(|(_, t)| t.exists()),
        "実績の退避先は実在する"
    );
    assert!(info.changed_any);
    assert_eq!(info.deleted_paths.len(), 2);
    assert!(info.items.is_empty(), "シェルのごみ箱の材料は無い");
}

/// 上限を超えたら 1 件も動かさない。出所の削除が呼ばれる・退避単位が残る、で落ちる。
#[test]
fn delete_job_too_large_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    // a.txt 5 バイト + d/b.txt 2 バイト = 7 > 6。
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 6)),
    ));
    assert!(
        matches!(res, Err(AppError::VirtualTrashTooLarge { .. })),
        "{res:?}"
    );
    assert!(deletes(&mock).is_empty(), "出所には触らない");
    assert!(entries(&root).is_empty(), "器も作らない");
    let info = info.expect("失敗しても実績は書く");
    assert!(!info.changed_any);
    assert!(info.virtual_trashed.is_empty());
}

/// 恒久削除には効かない。退避した・退避単位を作った、で落ちる。
#[test]
fn delete_job_permanent_bypasses_virtual_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        true,
        Some(policy(&root, 1024)),
    ));
    res.expect("恒久削除は成功する");
    assert!(entries(&root).is_empty());
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert!(
        mock.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "恒久削除の経路へ届く"
    );
}

/// 方針が無ければ（保持 0 日＝無効）従来どおり FS の削除へ渡す。退避した、で落ちる。
#[test]
fn delete_job_policy_none_keeps_legacy_path() {
    let (mock, fs) = remote();
    let (res, info) = run(delete_job(&fs, &["/r/a.txt"], false, None));
    res.expect("従来の削除は成功する");
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert_eq!(deletes(&mock), vec![vec![PathBuf::from("/r/a.txt")]]);
}

/// 期限切れの退避単位だけを掃除する。利用者の置いた物・期限内の退避単位は残す。
#[test]
fn delete_job_purges_expired_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let old = root.join("20000101-000000-00000000");
    let notes = root.join("my-notes");
    let fresh = root.join(entry_name(std::time::SystemTime::now(), 7));
    for d in [&old, &notes, &fresh] {
        std::fs::create_dir_all(d.join("0")).unwrap();
        std::fs::write(d.join("0").join("x"), b"x").unwrap();
    }
    let (_mock, fs) = remote();

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("退避は成功する");
    assert!(!old.exists(), "期限切れは消える");
    assert!(notes.exists(), "読めない名前は消さない");
    assert!(fresh.exists(), "期限内は消さない");
    assert_eq!(entries(&root).len(), 3, "my-notes・期限内・今回の 3 つ");
}

/// 出所の削除に失敗した項目は退避の実績に載らず、退避先の複製も残らない。
#[test]
fn delete_job_retained_source_drops_trash_copy_and_record() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/a.txt"), "locked".into());

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    assert!(res.is_err(), "出所の削除の失敗は報告する");
    let info = info.unwrap();
    assert!(
        info.virtual_trashed.is_empty(),
        "残った出所は退避扱いにしない"
    );
    assert!(!info.changed_any);
    assert!(entries(&root).is_empty(), "複製だけの退避単位は残さない");
}

/// 退避フォルダーの配下は退避しない（入れ子の退避を作らない）。同じグループの残りは退避する。
#[test]
fn delete_job_does_not_trash_items_inside_the_trash_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    let inside = root.join("x.txt");

    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt", inside.to_str().unwrap()],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("両方とも成功する");
    let info = info.unwrap();
    assert_eq!(info.virtual_trashed.len(), 1);
    assert_eq!(info.virtual_trashed[0].0, PathBuf::from("/r/a.txt"));
    assert!(
        deletes(&mock).contains(&vec![inside.clone()]),
        "配下の項目は従来の削除へ渡る"
    );
}

/// 退避した項目を元の場所へ戻し、空になった退避単位を片付ける。戻らない・退避単位が残る、で落ちる。
#[test]
fn restore_virtual_trash_job_moves_back_and_removes_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (_mock, fs) = remote();
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.unwrap();
    let trashed = info.unwrap().virtual_trashed;

    // 戻し先は別のモック（元の場所が空になった状態）。
    let dest_mock = Arc::new(MockFileSystem::new(vec![]));
    let dest: Arc<dyn FileSystem> = dest_mock.clone();
    let (res, info) = run(RestoreVirtualTrashJob {
        items: trashed.clone(),
        fs: dest,
        local_fs: Arc::new(LocalFileSystem::new()),
        shell_paths: Vec::new(),
        hwnd: None,
    });
    res.expect("戻しは成功する");
    assert_eq!(
        dest_mock.get_write_data(Path::new("/r/a.txt")).as_deref(),
        Some(&b"hello"[..]),
        "元の場所へ同じ中身で戻る"
    );
    let info = info.unwrap();
    assert_eq!(info.items, trashed, "戻せた分は実績に載る");
    assert!(info.changed_any);
    assert!(entries(&root).is_empty(), "空になった退避単位は消える");
}
