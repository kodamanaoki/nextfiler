//! 仮想ごみ箱（#1434）の退避と復元。
//!
//! 出所は「ごみ箱の無い保存先」を模したモック（`set_virtual_trash_support(true)`）、退避先は
//! 一時ディレクトリの実ローカル FS。退避先を実物にするのは、器・マニフェスト・掃除が実際に
//! ディスクへ何を残すかを測りたいから（モックの書き込み記録では「消えたか」が見えない）。

use super::super::jobs::{DeleteJob, FileJob, JobContext, RestoreItemsJob};
use super::super::virtual_trash_jobs::RestoreVirtualTrashJob;
use crate::application::job_manager::TransferUndoInfo;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo, TransferSource};
use crate::domain::job_ui::OverwriteChoice;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::virtual_trash::{MANIFEST_FILE, Manifest, VirtualTrashPolicy, entry_name};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// ジョブを実行し、結果と実績を返す（衝突は常に「上書き」）。
fn run(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    run_choosing(job, OverwriteChoice::Overwrite)
}

/// 衝突の答えを選んで実行する。
fn run_choosing(
    job: impl FileJob,
    choice: OverwriteChoice,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    // 退避先の片付け（ローカル FS の恒久削除）は IFileOperation を通るので COM が要る。本番の
    // ジョブスレッドは初期化済み。
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(choice);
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

/// `/r/a.txt` を 1 件退避し、その実績を返す。
fn trash_one(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let (_mock, fs) = remote();
    let (res, info) = run(delete_job(
        &fs,
        &["/r/a.txt"],
        false,
        Some(policy(root, 1024)),
    ));
    res.unwrap();
    info.unwrap().virtual_trashed
}

fn restore_job(
    items: Vec<(PathBuf, PathBuf)>,
    fs: Arc<dyn FileSystem>,
    shell_paths: Vec<PathBuf>,
) -> RestoreVirtualTrashJob {
    RestoreVirtualTrashJob {
        items,
        fs,
        local_fs: Arc::new(LocalFileSystem::new()),
        shell_paths,
        hwnd: None,
    }
}

/// 戻し先に同名があって［スキップ］したら、退避先は残り、戻した実績にも載らない。退避先を
/// 消す（戻せない消失）・実績に載せる（記録が「戻した」になる）、で落ちる。
#[test]
fn restore_skipped_on_conflict_keeps_the_trash_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (res, info) = run_choosing(
        restore_job(trashed.clone(), dest.clone(), Vec::new()),
        OverwriteChoice::Skip,
    );
    let _ = res;
    assert!(trashed[0].1.exists(), "スキップした項目の退避先は残す");
    let info = info.unwrap();
    assert!(info.items.is_empty(), "戻していない");
    assert!(!info.changed_any, "何も書いていない回は実変更にしない");
    assert!(dest.get_write_data(Path::new("/r/a.txt")).is_none());
}

/// 戻し先の既存を［上書き］した項目も、退避先は消さない（利用者の物と混ざった着地は
/// 「戻した」と言えない）。消す、で落ちる。
#[test]
fn restore_overwriting_an_existing_item_keeps_the_trash_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (_res, info) = run_choosing(
        restore_job(trashed.clone(), dest, Vec::new()),
        OverwriteChoice::Overwrite,
    );
    assert!(trashed[0].1.exists(), "上書きで着地した項目の退避先は残す");
    let info = info.unwrap();
    assert!(info.items.is_empty());
    // 「戻した」とは言えなくても宛先は変わっている。実変更の印を立てないと、履歴文脈なしの
    // 戻し（復元画面, #2714）で `Opaque` が積まれず、直後の `Z` が前の操作へ進む（PR P2）。
    assert!(info.changed_any, "上書きで戻した回も実変更");
}

/// 同じ削除でシェルのごみ箱へ送った分は、同じジョブが `restore_items` で戻し、戻せたら
/// ごみ箱内パスを実績へ載せる。呼ばない・載せない、で落ちる。
#[test]
fn restore_also_undeletes_the_shell_part_of_a_mixed_delete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    let bin = PathBuf::from("C:/$Recycle.Bin/S-1/$R1.txt");
    let (res, info) = run(restore_job(
        trashed.clone(),
        dest.clone(),
        vec![bin.clone()],
    ));
    res.expect("両方とも戻る");
    assert!(
        dest.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::RestoreItems(p) if p == &vec![bin.clone()])),
        "シェルの復元を呼ぶ"
    );
    let items = info.unwrap().items;
    assert!(
        items.contains(&(bin.clone(), bin)),
        "シェル側の済みを実績に載せる"
    );
    assert!(items.contains(&trashed[0]), "退避側も戻る");
}

/// 退避フォルダーの**祖先**の削除は退避しない（自分自身の配下へ運ぼうとしない）。
#[test]
fn delete_job_does_not_trash_an_ancestor_of_the_trash_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app").join("virtual-trash");
    let (mock, fs) = remote();
    let ancestor = dir.path().join("app");

    let (res, info) = run(delete_job(
        &fs,
        &[ancestor.to_str().unwrap()],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("従来の削除へ渡る");
    assert!(info.unwrap().virtual_trashed.is_empty());
    assert_eq!(deletes(&mock), vec![vec![ancestor]]);
}

fn opened(mock: &MockFileSystem) -> bool {
    mock.calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| matches!(c, CallLog::OpenRead(_)))
}

/// `request_delete_items` は、方針が設定されていても仮想ごみ箱を通さない（Undo の生成物の削除・
/// 外部への移動の出所削除が使う入口。退避すると上限で取り消しや移動が止まる）。利用者の削除の
/// 入口だけが退避する（陽性対照）。前者が退避する（出所を読む）、で落ちる。
#[test]
fn only_the_user_delete_request_uses_the_virtual_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let jm = crate::application::job_manager::JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    jm.set_virtual_trash(Some(policy(&root, 1024)));

    let (plain, plain_fs) = remote();
    jm.request_delete_items(
        TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &plain_fs),
        None,
    );
    crate::tests::wait::until(|| !deletes(&plain).is_empty(), "従来の削除");
    assert!(!opened(&plain), "退避しない（出所を読まない）");
    assert!(entries(&root).is_empty());

    let (user, user_fs) = remote();
    jm.request_delete_items_to_virtual_trash(
        TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &user_fs),
        None,
        jm.virtual_trash(),
    );
    crate::tests::wait::until(|| !deletes(&user).is_empty(), "退避の後段の削除");
    assert!(opened(&user), "利用者の削除は退避する（陽性対照）");
    assert_eq!(entries(&root).len(), 1);
}

/// 衝突で［両方残す］を選んで別名に着地した項目は、実績に**着地したパス**で載る（元パスの
/// 既存物を「戻した」と載せると、やり直しがそれを消しにいく）。元パスで載せる、で落ちる。
#[test]
fn restore_kept_both_reports_the_actual_landing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let trashed = trash_one(&root);
    let dest = Arc::new(MockFileSystem::new(vec!["/r/a.txt"]));
    let (_res, info) = run_choosing(
        restore_job(trashed.clone(), dest, Vec::new()),
        OverwriteChoice::KeepBoth,
    );
    let items = info.unwrap().items;
    assert_eq!(items.len(), 1, "別名で戻った");
    assert_ne!(items[0].0, PathBuf::from("/r/a.txt"), "元パスで載せない");
    assert_eq!(items[0].1, trashed[0].1, "退避先で引き当てられる");
    assert!(!trashed[0].1.exists(), "戻せた分の退避先は消える");
}

/// 出所の削除が途中で止まった**フォルダー**の退避先は残す（消えた子の唯一のコピー）。器ごと
/// 消さず、実変更として扱う。複製を消す・器を消す・実変更にしない、で落ちる。
#[test]
fn delete_job_keeps_the_trash_copy_of_a_partially_deleted_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/d"), "permission denied".into());

    let (res, info) = run(delete_job(&fs, &["/r/d"], false, Some(policy(&root, 1024))));
    assert!(res.is_err(), "出所の削除の失敗は報告する");
    let info = info.unwrap();
    assert!(
        info.virtual_trashed.is_empty(),
        "取り消しの記録には載せない"
    );
    assert!(
        info.changed_any,
        "配下が消えたかもしれないので実変更として扱う"
    );
    let es = entries(&root);
    assert_eq!(es.len(), 1, "器は残す");
    assert_eq!(
        std::fs::read(es[0].join("0").join("d").join("b.txt")).unwrap(),
        b"bb",
        "フォルダーの複製を残す"
    );
}

/// manifest の各項目に FS が返した正規ロケーション（正規 URL）が載る。書かない・別の綴りで書くと
/// 落ちる。FS が場所を返さない（既定）ときは `location` を書かない。
#[test]
fn manifest_records_item_location() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_item_location_base(Some(VirtualPath::Sftp {
        host: "h".into(),
        port: 22,
        user: "alice".into(),
        path: "/".into(),
    }));

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    res.expect("退避は成功する");
    let es = entries(&root);
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(es[0].join(MANIFEST_FILE)).unwrap()).unwrap();
    let locations: Vec<Option<&str>> = manifest
        .items
        .iter()
        .map(|i| i.location.as_deref())
        .collect();
    assert_eq!(
        locations,
        vec![
            Some("sftp://alice@h:22/r/a.txt"),
            Some("sftp://alice@h:22/r/d")
        ]
    );
    assert!(manifest.items.iter().all(|i| !i.partial));
}

/// 出所の削除が途中で止まったフォルダーだけが manifest で `partial = true` になる。書き直さない・
/// 全項目に立てる・別の項目に立てる、で落ちる。
#[test]
fn partial_folder_is_marked_in_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let (mock, fs) = remote();
    mock.set_error(PathBuf::from("/r/d"), "permission denied".into());

    let (res, _) = run(delete_job(
        &fs,
        &["/r/a.txt", "/r/d"],
        false,
        Some(policy(&root, 1024)),
    ));
    assert!(res.is_err(), "出所の削除の失敗は報告する");
    let es = entries(&root);
    assert_eq!(es.len(), 1, "器は残す");
    let manifest =
        Manifest::from_toml(&std::fs::read_to_string(es[0].join(MANIFEST_FILE)).unwrap()).unwrap();
    let flags: Vec<(&str, bool)> = manifest
        .items
        .iter()
        .map(|i| (i.original.as_str(), i.partial))
        .collect();
    assert_eq!(flags, vec![("/r/a.txt", false), ("/r/d", true)]);
}

// ---- 一覧（catalog）と片付けジョブ（#2714） ----

use super::super::virtual_trash_jobs::DiscardVirtualTrashJob;
use crate::application::virtual_trash_catalog::list_entries;
use crate::domain::virtual_trash::ManifestItem;

const OLD_ENTRY: &str = "20260101-000000-00000001";
const NEW_ENTRY: &str = "20260201-000000-00000002";

fn manifest_item(group: u32, original: &str, name: &str, location: Option<&str>) -> ManifestItem {
    ManifestItem {
        group,
        original: original.to_string(),
        name: name.to_string(),
        location: location.map(str::to_string),
        partial: false,
    }
}

/// `<root>\<entry>` を作り、manifest と、`present` の `(group, name, 中身 or None=フォルダー)` を置く。
fn make_entry(
    root: &Path,
    entry: &str,
    items: Vec<ManifestItem>,
    present: &[(u32, &str, Option<&[u8]>)],
) -> PathBuf {
    let dir = root.join(entry);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = Manifest {
        deleted_at: "2026-01-01T00:00:00Z".into(),
        source: String::new(),
        items,
    };
    std::fs::write(dir.join(MANIFEST_FILE), manifest.to_toml().unwrap()).unwrap();
    for (group, name, data) in present {
        let p = dir.join(group.to_string()).join(name);
        match data {
            Some(d) => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, d).unwrap();
            }
            None => std::fs::create_dir_all(&p).unwrap(),
        }
    }
    dir
}

fn local() -> Arc<dyn FileSystem> {
    Arc::new(LocalFileSystem::new())
}

fn discard_job(root: &Path, targets: Vec<PathBuf>) -> DiscardVirtualTrashJob {
    DiscardVirtualTrashJob {
        root: root.to_path_buf(),
        local_fs: local(),
        targets,
        hwnd: None,
    }
}

/// 利用者のフォルダーは出ない・実体の無い項目は出ない・新しい順。
#[test]
fn list_skips_foreign_names_and_missing_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    std::fs::create_dir_all(root.join("my-notes")).unwrap();
    make_entry(
        &root,
        OLD_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
            manifest_item(0, "C:\\x\\gone.txt", "gone.txt", None),
        ],
        &[(0, "b.txt", Some(b"b"))],
    );
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    let names: Vec<_> = es
        .iter()
        .map(|e| e.dir.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![NEW_ENTRY, OLD_ENTRY],
        "新しい順・my-notes は出ない"
    );
    let items: Vec<_> = es[0].items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(items, vec!["b.txt"], "実体の無い項目は出ない");
    assert!(es[0].deleted_at.is_some());
    assert!(list_entries(fs.as_ref(), &dir.path().join("nothing")).is_empty());
}

/// manifest が壊れた／無い器は捨てずに unreadable で返る。
#[test]
fn unreadable_manifest_is_listed_not_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let broken = root.join(OLD_ENTRY);
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(MANIFEST_FILE), "これは toml ではない = = =").unwrap();
    std::fs::create_dir_all(root.join(NEW_ENTRY)).unwrap();
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    assert_eq!(es.len(), 2);
    assert!(es.iter().all(|e| e.unreadable && e.items.is_empty()));
}

/// 戻す先・partial・is_dir が項目に載る。
#[test]
fn list_resolves_targets_and_flags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let mut part = manifest_item(0, "/r/d", "d", Some("sftp://h/r/d"));
    part.partial = true;
    make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "/r/a.txt", "a.txt", Some("sftp://h/r/a.txt")),
            manifest_item(1, "/home/a", "old.txt", None),
            part,
        ],
        &[
            (0, "a.txt", Some(b"a")),
            (1, "old.txt", Some(b"o")),
            (0, "d", None),
        ],
    );
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    let by = |n: &str| es[0].items.iter().find(|i| i.name == n).unwrap();
    assert!(by("a.txt").target.is_some());
    assert!(!by("a.txt").partial);
    assert!(
        by("old.txt").target.is_none(),
        "旧形式の /home/a は戻せない"
    );
    assert!(by("d").partial && by("d").target.is_some());
}

/// manifest の `name` が単一の実名でない（`..` で抜ける・絶対パス）単位は、項目を 1 つも
/// 出さずに読めない単位として扱う。名前を信じてパスを組むと、［元に戻す］が退避単位の外を
/// 運んで恒久削除し、［完全に削除］が外を消す（self-review medium）。
#[test]
fn manifest_with_escaping_names_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    // 退避単位の外に実在する物（`join` で指されうる先）。
    let outside = dir.path().join("Documents");
    std::fs::create_dir_all(&outside).unwrap();
    for (entry, name) in [
        (OLD_ENTRY, r"..\..\Documents".to_string()),
        (NEW_ENTRY, outside.to_string_lossy().into_owned()),
    ] {
        make_entry(
            &root,
            entry,
            vec![manifest_item(0, r"C:\x\a.txt", &name, None)],
            &[],
        );
    }
    let fs = local();
    let es = list_entries(fs.as_ref(), &root);
    assert_eq!(es.len(), 2);
    assert!(
        es.iter().all(|e| e.unreadable && e.items.is_empty()),
        "{es:?}"
    );
}

/// 器の全項目を指すと器ごと消える。
#[test]
fn discard_removes_items_and_emptied_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\a.txt", "a.txt", None),
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
        ],
        &[(0, "a.txt", Some(b"a")), (0, "b.txt", Some(b"b"))],
    );
    let (res, info) = run(discard_job(
        &root,
        vec![entry.join("0").join("a.txt"), entry.join("0").join("b.txt")],
    ));
    res.expect("片付けは成功する");
    assert!(!entry.exists(), "空になった器は消える");
    assert!(root.exists());
    assert!(info.expect("実績を書く").changed_any);
}

/// 一部だけ指すと、器と残りは残る。
#[test]
fn discard_keeps_entry_with_remaining_items() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![
            manifest_item(0, "C:\\x\\a.txt", "a.txt", None),
            manifest_item(0, "C:\\x\\b.txt", "b.txt", None),
        ],
        &[(0, "a.txt", Some(b"a")), (0, "b.txt", Some(b"b"))],
    );
    let (res, _) = run(discard_job(&root, vec![entry.join("0").join("a.txt")]));
    res.unwrap();
    assert!(!entry.join("0").join("a.txt").exists());
    assert!(entry.join("0").join("b.txt").exists(), "残りは残る");
    assert!(entry.join(MANIFEST_FILE).exists(), "器は残る");
}

/// root の外・root 自身を混ぜると何も消さずに失敗する（root 内の target も消えない）。
#[test]
fn discard_refuses_paths_outside_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let entry = make_entry(
        &root,
        NEW_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"x").unwrap();
    let inside = entry.join("0").join("a.txt");

    let (res, _) = run(discard_job(&root, vec![inside.clone(), outside.clone()]));
    assert!(matches!(res, Err(AppError::InvalidPath(_))));
    let (res, _) = run(discard_job(&root, vec![inside.clone(), root.clone()]));
    assert!(matches!(res, Err(AppError::InvalidPath(_))));
    let (res, _) = run(discard_job(
        &root,
        vec![inside.clone(), dir.path().to_path_buf()],
    ));
    assert!(matches!(res, Err(AppError::InvalidPath(_))), "祖先も拒否");
    // 前方一致は通るが `..` で root の外へ抜ける形（self-review medium）。
    let escaping = entry
        .join("0")
        .join("..")
        .join("..")
        .join("..")
        .join("outside.txt");
    let (res, _) = run(discard_job(&root, vec![inside.clone(), escaping]));
    assert!(matches!(res, Err(AppError::InvalidPath(_))), "`..` も拒否");
    // root 直下の退避単位の形でない物（利用者が置いた物）。
    let notes = root.join("my-notes");
    std::fs::create_dir_all(&notes).unwrap();
    let (res, _) = run(discard_job(&root, vec![inside.clone(), notes.clone()]));
    assert!(
        matches!(res, Err(AppError::InvalidPath(_))),
        "利用者の物も拒否"
    );
    assert!(inside.exists(), "root 内の target も消えていない");
    assert!(outside.exists());
    assert!(notes.exists());
}

/// 器のフォルダーそのものを指すと消える（「すべて空にする」）。
#[test]
fn discard_accepts_entry_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("virtual-trash");
    let e1 = make_entry(
        &root,
        OLD_ENTRY,
        vec![manifest_item(0, "C:\\x\\a.txt", "a.txt", None)],
        &[(0, "a.txt", Some(b"a"))],
    );
    let e2 = make_entry(&root, NEW_ENTRY, vec![], &[]);
    let (res, _) = run(discard_job(&root, vec![e1.clone(), e2.clone()]));
    res.unwrap();
    assert!(!e1.exists() && !e2.exists());
}

// ─── サーバー側ごみ箱の復元（#2712）────────────────────────────────────────────

/// シェルを持たず `supports_trash_restore` を宣言する FS（Google Drive 相当）の Delete の Undo は
/// `restore_trashed` を `paths` と `names` のまま 1 回呼ぶ。ジョブがシェル限定のままだと
/// 「未対応」で落ち、`names` を捨てると記録が合わず落ちる。
#[test]
fn restore_items_job_uses_trash_restore_without_shell() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    assert!(mock.as_shell_actionable().is_none());
    let paths = vec![PathBuf::from("gdrive://A"), PathBuf::from("gdrive://B")];
    let names = vec!["a.txt".to_string(), "b.txt".to_string()];
    let (res, info) = run(RestoreItemsJob {
        paths: paths.clone(),
        origins: paths.clone(),
        names: Some(names.clone()),
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    // 削除の逆順に渡す（#2713）。表示名も同じ順に並べ替わっていること。
    let rev_paths: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    let rev_names: Vec<String> = names.iter().rev().cloned().collect();
    let info = info.expect("実績を載せる");
    assert_eq!(
        info.items,
        rev_paths
            .iter()
            .map(|p| (p.clone(), p.clone()))
            .collect::<Vec<_>>()
    );
    assert!(info.trash_gone.is_empty());
    assert!(info.changed_any);
    let calls: Vec<_> = mock
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::RestoreTrashed(..)))
        .collect();
    assert_eq!(calls.len(), 1, "restore_trashed は 1 回");
    assert!(matches!(
        &calls[0],
        CallLog::RestoreTrashed(p, n) if p == &rev_paths && n.as_ref() == Some(&rev_names)
    ));
}

/// シェルも `supports_trash_restore` も無い FS では未対応エラーで、何も呼ばない。
#[test]
fn restore_items_job_rejects_fs_without_any_restore() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    let (res, _info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("/r/a.txt")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    assert!(res.is_err());
    assert!(
        !mock
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::RestoreTrashed(..)))
    );
}

/// ごみ箱にも無い項目は `trash_gone` に載り、戻せた項目だけ `items` に載る。ジョブはエラーで
/// 返る（トースト用）。実績を載せない・`gone` を `items` に混ぜる、で落ちる。
#[test]
fn restore_items_job_reports_gone_items() {
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    mock.set_trash_restore_gone(vec![PathBuf::from("gdrive://B")]);
    let (res, info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("gdrive://A"), PathBuf::from("gdrive://B")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    assert!(matches!(res, Err(AppError::PathNotFound(_))));
    let info = info.expect("失敗でも実績を載せる");
    assert_eq!(
        info.items,
        vec![(PathBuf::from("gdrive://A"), PathBuf::from("gdrive://A"))]
    );
    assert_eq!(info.trash_gone, vec![PathBuf::from("gdrive://B")]);
}

/// `origins` は `restore_trashed` の `TrashedItem::src`、`paths` は `trash`（鍵）として渡る（#2713）。
/// 入れ違えたり `origins` を捨てたりすると落ちる。長さが合わない記録では `src` に鍵を入れる。
#[test]
fn restore_job_passes_origins_to_restore_trashed() {
    use crate::domain::file_system::TrashedItem;
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    let (res, info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("key://1"), PathBuf::from("key://2")],
        origins: vec![PathBuf::from("/orig/a.txt"), PathBuf::from("/orig/b.txt")],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    let batches = mock.restored_items.lock().unwrap().clone();
    // 削除の逆順に渡す（#2713。親子を同じ削除に入れたとき、親を先に戻さないと子が 404 で
    // 「もう戻せない」に落ちる）。落ちる条件: 記録の順のまま渡す実装。
    assert_eq!(
        batches,
        vec![vec![
            TrashedItem {
                src: PathBuf::from("/orig/b.txt"),
                trash: PathBuf::from("key://2"),
            },
            TrashedItem {
                src: PathBuf::from("/orig/a.txt"),
                trash: PathBuf::from("key://1"),
            },
        ]]
    );
    // 履歴の照合は鍵で行うので、実績も鍵。
    let info = info.expect("実績を載せる");
    assert_eq!(
        info.items,
        vec![
            (PathBuf::from("key://2"), PathBuf::from("key://2")),
            (PathBuf::from("key://1"), PathBuf::from("key://1")),
        ]
    );

    // 長さの合わない origins は無視し、`src` に鍵を入れる。
    let mock = Arc::new(MockFileSystem::new(vec![]));
    mock.set_trash_restore_support(true);
    let (res, _info) = run(RestoreItemsJob {
        paths: vec![PathBuf::from("key://1")],
        origins: vec![],
        names: None,
        fs: mock.clone(),
        hwnd: None,
    });
    res.expect("trash restore should succeed");
    let batches = mock.restored_items.lock().unwrap().clone();
    assert_eq!(batches[0][0].src, PathBuf::from("key://1"));
}
