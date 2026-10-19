//! ジョブが宣言する「操作の対象」（`FileJob::log_subjects`、#1449）と、完了通知での受け渡し。
//!
//! 記録するのは実体を変えうるジョブだけで、読むだけのジョブは `None` を返す。対象はラベル
//! （要約）ではなくジョブ自身から取る——Undo/Redo で投入されたジョブはラベルの合流点を通らない。

use super::super::*;
use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
use crate::application::folder_sync::{
    SyncCopy, SyncDelete, SyncDirection, SyncMode, SyncPlan, SyncScan,
};
use crate::application::operation_log::OperationSubjects;
use crate::domain::file_system::RenameIntent;
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::{CapturingFileOperationNotifier, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn mock() -> (Arc<MockFileSystem>, Arc<dyn FileSystem>) {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\a.txt",
        "C:\\src\\b.txt",
    ]));
    let dyn_fs: Arc<dyn FileSystem> = fs.clone();
    (fs, dyn_fs)
}

/// 表示名を**パスと違う綴り**にして、名前をパスから導いていないことも縛る。
fn sources(fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
    TransferSource::all_from(
        vec![
            PathBuf::from("C:\\src\\a.txt"),
            PathBuf::from("C:\\src\\b.txt"),
        ],
        vec!["表示A".to_string(), "表示B".to_string()],
        fs,
    )
}

fn copy_job(fs: &Arc<dyn FileSystem>) -> CopyJob {
    CopyJob {
        items: sources(fs),
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

struct NoopSizeNotifier;
impl FolderSizeNotifier for NoopSizeNotifier {
    fn notify_folder_size(&self, _payload: FolderSizeUpdate) {}
}

fn names_and_paths(s: &OperationSubjects) -> Vec<(&str, &str)> {
    s.items
        .iter()
        .map(|i| (i.name.as_str(), i.path.as_str()))
        .collect()
}

#[test]
fn copy_job_declares_sources_and_destination() {
    let (_, fs) = mock();
    let s = copy_job(&fs).log_subjects().expect("コピーは記録対象");
    assert_eq!(
        names_and_paths(&s),
        vec![("表示A", "C:\\src\\a.txt"), ("表示B", "C:\\src\\b.txt")]
    );
    assert_eq!(s.total, 2);
    assert_eq!(s.destination.as_deref(), Some("C:\\dest"));
}

#[test]
fn move_job_declares_sources_and_destination() {
    let (_, fs) = mock();
    let job = MoveJob {
        items: sources(&fs),
        dest: PathBuf::from("D:\\moved"),
        dest_fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let s = job.log_subjects().expect("移動は記録対象");
    assert_eq!(
        names_and_paths(&s),
        vec![("表示A", "C:\\src\\a.txt"), ("表示B", "C:\\src\\b.txt")]
    );
    assert_eq!(s.destination.as_deref(), Some("D:\\moved"));
}

/// 恒久削除は Undo の対象外だが、だからこそ操作ログに残る。
#[test]
fn permanent_delete_declares_every_item() {
    let (_, fs) = mock();
    for permanent in [true, false] {
        let job = DeleteJob {
            items: sources(&fs),
            hwnd: None,
            permanent,
            virtual_trash: None,
        };
        let s = job
            .log_subjects()
            .unwrap_or_else(|| panic!("削除は記録対象 (permanent={permanent})"));
        assert_eq!(s.total, 2, "permanent={permanent}");
        assert_eq!(s.items[0].name, "表示A");
        assert_eq!(s.destination, None, "削除に宛先は無い");
    }
}

#[test]
fn rename_job_declares_from_and_to() {
    let (_, fs) = mock();
    let job = RenameJob {
        target: PathBuf::from("C:\\src\\a.txt"),
        new_name: "z.txt".to_string(),
        intent: RenameIntent::NewName,
        fs,
        hwnd: None,
    };
    let s = job.log_subjects().expect("改名は記録対象");
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].path, "C:\\src\\a.txt");
    assert_eq!(s.items[0].to.as_deref(), Some("C:\\src\\z.txt"));
}

#[test]
fn batch_rename_declares_each_pair() {
    let (_, fs) = mock();
    let entry = |old: &str, new: &str, status| RenamePlanEntry {
        old_path: PathBuf::from(format!("C:\\src\\{old}")),
        old_name: old.to_string(),
        new_name: new.to_string(),
        new_path: PathBuf::from(format!("C:\\src\\{new}")),
        status,
    };
    let job = BatchRenameJob {
        plan: RenamePlan {
            entries: vec![
                entry("a.txt", "x.txt", EntryStatus::Ok),
                entry("same.txt", "same.txt", EntryStatus::Unchanged),
                entry("b.txt", "y.txt", EntryStatus::Ok),
            ],
        },
        intent: RenameIntent::NewName,
        fs,
        hwnd: None,
    };
    let s = job.log_subjects().expect("一括改名は記録対象");
    // 実行しない項目（変化なし）は載せない。
    assert_eq!(s.total, 2);
    assert_eq!(s.items[0].name, "a.txt");
    assert_eq!(s.items[0].path, "C:\\src\\a.txt");
    assert_eq!(s.items[0].to.as_deref(), Some("C:\\src\\x.txt"));
    assert_eq!(s.items[1].path, "C:\\src\\b.txt");
    assert_eq!(s.items[1].to.as_deref(), Some("C:\\src\\y.txt"));
}

#[test]
fn sync_apply_declares_deletes_and_copies() {
    let (_, fs) = mock();
    let vp = |p: &str| VirtualPath::from_physical(PathBuf::from(p));
    let job = SyncApplyJob {
        plan: SyncPlan {
            mode: SyncMode::Mirror,
            options: Default::default(),
            deletes: vec![SyncDelete {
                target: vp("C:\\dst\\gone.txt"),
                relative: "gone.txt".to_string(),
                is_dir: false,
            }],
            copies: vec![SyncCopy {
                source: vp("C:\\src\\new.txt"),
                dest_dir: vp("C:\\dst"),
                relative: "new.txt".to_string(),
                is_dir: false,
                size: 1,
                overwrite: false,
                direction: SyncDirection::ToTarget,
            }],
        },
        source_fs: fs.clone(),
        target_fs: fs,
        hwnd: None,
        timestamp_tolerance: Default::default(),
    };
    let s = job.log_subjects().expect("同期の適用は記録対象");
    assert_eq!(
        names_and_paths(&s),
        vec![
            ("gone.txt", "C:\\dst\\gone.txt"),
            ("new.txt", "C:\\src\\new.txt")
        ]
    );
    assert_eq!(s.total, 2);
    // 書き込む先（上書きされうる右側）を宛先パスで引けるよう、コピーは項目ごとに `to` を持つ
    // （PR レビュー P2。同期は `transfer_undo` を作らないので、完了後の確かめ直しでは補えない）。
    assert_eq!(s.items[1].to.as_deref(), Some("C:\\dst\\new.txt"));
    assert_eq!(s.items[0].to, None, "削除には行き先が無い");
}

/// ID 方式（Google Drive）の宛先へ同期したコピーは、宛先フォルダーの表示パスと子の名前、
/// 宛先フォルダーの id を残す（PR レビュー P2）。`join` → `to_fs_path` で組むと子の**名前**
/// だけが id の位置に入り、別のクラウドフォルダーへの同期と区別が付かなくなる。
#[test]
fn sync_into_an_id_based_folder_keeps_the_folder_identity() {
    let (_, fs) = mock();
    let gd = VirtualPath::GoogleDrive {
        segments: vec![
            ("root".to_string(), "Google Drive".to_string()),
            ("12345".to_string(), "Backup".to_string()),
        ],
    };
    let job = SyncApplyJob {
        plan: SyncPlan {
            mode: SyncMode::Update,
            options: Default::default(),
            deletes: Vec::new(),
            copies: vec![SyncCopy {
                source: VirtualPath::from_physical(PathBuf::from("C:\\src\\new.txt")),
                dest_dir: gd,
                relative: "new.txt".to_string(),
                is_dir: false,
                size: 1,
                overwrite: false,
                direction: SyncDirection::ToTarget,
            }],
        },
        source_fs: fs.clone(),
        target_fs: fs,
        hwnd: None,
        timestamp_tolerance: Default::default(),
    };
    let s = job.log_subjects().expect("同期の適用は記録対象");
    let to = s.items[0].to.clone().expect("コピーは行き先を持つ");
    assert_ne!(to, "new.txt", "子の名前だけになっている");
    assert!(
        to.starts_with("Google Drive/Backup/new.txt"),
        "宛先フォルダーの表示パスと子の名前が無い: {to}"
    );
    assert!(to.contains("12345"), "宛先フォルダーの id が無い: {to}");
}

/// フォルダー作成は**実際に作ったもの**で記録する（PR レビュー P2）。実績は `(親, 作ったもの)`
/// なので既定の照合は当たらない。合成した `{親}/{名前}` のままだと、id ベースのクラウドでは
/// 存在しないパス、シェルが `名前 (2)` へ作り直したローカルでは別の既存フォルダーを指す。
#[test]
fn created_dir_is_recorded_where_it_was_actually_created() {
    let (_, fs) = mock();
    let job = CreateDirJob {
        parent_path: PathBuf::from("C:\\src"),
        name: "new".to_string(),
        fs,
        hwnd: None,
    };
    let mut s = job.log_subjects().expect("作成は記録対象");
    job.land_subjects(
        &mut s,
        &TransferUndoInfo {
            items: vec![(PathBuf::from("C:\\src"), PathBuf::from("C:\\src\\new (2)"))],
            ..Default::default()
        },
    );
    assert_eq!(s.items[0].path, "C:\\src\\new (2)");
    assert_eq!(
        s.items[0].name, "new",
        "名前は宣言のまま（パスから導かない）"
    );
}

/// 一括フォルダー作成の実績の右は「その項目を持つ最上位の新しいフォルダー」で、着地先では
/// ない。既定の照合を使うと、行き先へ最上位のフォルダーが書かれてしまう。
#[test]
fn bulk_created_dirs_do_not_take_the_owning_root_as_a_destination() {
    let (_, fs) = mock();
    let job = CreateDirsJob {
        parent_path: PathBuf::from("C:\\src"),
        entries: vec![vec!["a".to_string(), "b".to_string()]],
        fs,
        hwnd: None,
        outcome: Default::default(),
    };
    let mut s = job.log_subjects().expect("作成は記録対象");
    let key = PathBuf::from(&s.items[0].path);
    job.land_subjects(
        &mut s,
        &TransferUndoInfo {
            items: vec![(key, PathBuf::from("C:\\src\\a"))],
            ..Default::default()
        },
    );
    assert_eq!(s.items[0].to, None);
}

/// 読むだけのジョブは記録しない（新しい操作ログの行を増やさない）。
#[test]
fn read_only_jobs_declare_nothing() {
    use crate::application::file_hash::{HashAlgorithm, HashTarget};
    let (_, fs) = mock();
    let hash = FileHashJob {
        items: vec![HashTarget {
            path: PathBuf::from("C:\\src\\a.txt"),
            name: "a.txt".to_string(),
            size: 1,
        }],
        fs: fs.clone(),
        algorithms: HashAlgorithm::ALL.to_vec(),
        verifier: None,
        collected: Arc::new(Mutex::new(Vec::new())),
    };
    assert!(hash.log_subjects().is_none(), "FileHashJob");

    let scan = SyncScanJob {
        source_root: VirtualPath::from_physical(PathBuf::from("C:\\src")),
        target_root: VirtualPath::from_physical(PathBuf::from("C:\\dst")),
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        collected: Arc::new(Mutex::new(SyncScan::default())),
        timestamp_tolerance: Default::default(),
        compare_content: false,
    };
    assert!(scan.log_subjects().is_none(), "SyncScanJob");

    let size = FolderSizeJob {
        targets: Vec::new(),
        fs,
        collected: Arc::new(Mutex::new(Default::default())),
        notifier: Arc::new(NoopSizeNotifier),
        mask: None,
        on_disk: false,
    };
    assert!(size.log_subjects().is_none(), "FolderSizeJob");
}

#[test]
fn run_job_carries_subjects_to_the_completion() {
    let (_, fs) = mock();
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.submit(Box::new(copy_job(&fs)));
    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let carried = notifier.subjects.lock().unwrap();
    assert_eq!(carried.len(), 1);
    let s = carried[0]
        .as_ref()
        .expect("完了通知にジョブの宣言した対象が載るべき");
    assert_eq!(s.total, 2);
    assert_eq!(s.destination.as_deref(), Some("C:\\dest"));
}

/// 待機中にキャンセルされたジョブも、実行はされないが対象は完了通知に載る（何をしようとして
/// 止めたかが操作ログの材料になる）。
#[test]
fn cancelled_before_start_still_carries_subjects() {
    struct GateJob {
        started: Arc<AtomicBool>,
        gate: Arc<AtomicBool>,
    }
    impl FileJob for GateJob {
        fn op_type(&self) -> usize {
            file_op::CREATE_DIR
        }
        fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
            self.started.store(true, Ordering::SeqCst);
            let mut waited = 0;
            while !self.gate.load(Ordering::SeqCst) && waited < 5000 {
                std::thread::sleep(std::time::Duration::from_millis(1));
                waited += 1;
            }
            Ok(())
        }
        fn log_subjects(&self) -> Option<OperationSubjects> {
            None
        }
    }

    let (_, fs) = mock();
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    let started = Arc::new(AtomicBool::new(false));
    let gate = Arc::new(AtomicBool::new(false));
    manager.submit(Box::new(GateJob {
        started: started.clone(),
        gate: gate.clone(),
    }));
    let mut waited = 0;
    while !started.load(Ordering::SeqCst) && waited < 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        waited += 1;
    }
    assert!(
        started.load(Ordering::SeqCst),
        "先行ジョブがワーカーを占有する"
    );

    let id = manager.submit(Box::new(copy_job(&fs)));
    manager.request_cancel(id);
    gate.store(true, Ordering::SeqCst);
    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    let (_, res) = completions
        .iter()
        .find(|(op, _)| *op == file_op::COPY_ITEMS)
        .expect("コピーの完了");
    assert_eq!(res, &Err(AppError::OperationCancelled.to_string()));
    // 先行ジョブ（記録しない）が先、キャンセルされたコピーが後。
    let carried = notifier.subjects.lock().unwrap();
    assert_eq!(carried.len(), 2);
    assert!(carried[0].is_none(), "記録しないジョブは None");
    assert_eq!(carried[1].as_ref().map(|s| s.total), Some(2));
}

/// 改名の着地が計画と違えば（衝突回避の `b (2).txt`、#2353）、記録の行き先は実績になる。
/// 計画値のままだと、操作ログが**別の既存ファイル**を「行き先」として指す（セルフレビュー high）。
#[test]
fn rename_records_where_it_actually_landed() {
    let (_, fs) = mock();
    let job = RenameJob {
        target: PathBuf::from("C:\\src\\a.txt"),
        new_name: "b.txt".to_string(),
        intent: RenameIntent::NewName,
        fs,
        hwnd: None,
    };
    let mut s = job.log_subjects().expect("改名は記録対象");
    job.land_subjects(
        &mut s,
        &TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\src\\b (2).txt"),
            )],
            ..Default::default()
        },
    );
    assert_eq!(s.items[0].to.as_deref(), Some("C:\\src\\b (2).txt"));
}

/// 新規ファイルは実行時に一意名へ採番される。記録は**実際に作ったもの**になる——`run_job` が
/// 実績で確かめ直すことを、完了通知に載った対象で見る。
#[test]
fn created_file_is_recorded_under_its_actual_name() {
    let (_, fs) = mock();
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.submit(Box::new(CreateFileJob {
        parent_path: PathBuf::from("C:\\src"),
        // 既にある名前なので、ジョブは別の名前へ採番する。
        base_name: "a.txt".to_string(),
        fs,
        hwnd: None,
    }));
    notifier.wait_for_completion(file_op::CREATE_FILE);

    let carried = notifier.subjects.lock().unwrap();
    let s = carried[0].as_ref().expect("作成は記録対象");
    assert_eq!(s.items.len(), 1);
    assert_ne!(
        s.items[0].path, "C:\\src\\a.txt",
        "計画値（既存のファイル）のまま記録している"
    );
    assert!(
        s.items[0].path.starts_with("C:\\src\\"),
        "作った場所が記録されていない: {:?}",
        s.items[0]
    );
    assert_eq!(
        std::path::Path::new(&s.items[0].path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some(s.items[0].name.clone())
    );
}
