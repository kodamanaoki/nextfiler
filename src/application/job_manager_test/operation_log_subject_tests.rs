//! The "operation subjects" a job declares (`FileJob::log_subjects`, #1449) and how they are handed
//! over in the completion notification.
//!
//! Only jobs that can change the underlying items are recorded; read-only jobs return `None`. The
//! subjects are taken from the job itself rather than from the label (summary) — jobs submitted by
//! Undo/Redo do not pass through the label's merge point.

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

/// Gives the display names a **spelling different from the path**, which also pins down that the
/// names are not derived from the path.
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
        probe_sources: Vec::new(),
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
    let s = copy_job(&fs)
        .log_subjects()
        .expect("a copy is a recorded subject");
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
        probe_sources: Vec::new(),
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
    let s = job.log_subjects().expect("a move is a recorded subject");
    assert_eq!(
        names_and_paths(&s),
        vec![("表示A", "C:\\src\\a.txt"), ("表示B", "C:\\src\\b.txt")]
    );
    assert_eq!(s.destination.as_deref(), Some("D:\\moved"));
}

/// A permanent deletion is outside Undo, but that is exactly why it stays in the operation log.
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
            .unwrap_or_else(|| panic!("a deletion is a recorded subject (permanent={permanent})"));
        assert_eq!(s.total, 2, "permanent={permanent}");
        assert_eq!(s.items[0].name, "表示A");
        assert_eq!(s.destination, None, "a deletion has no destination");
    }
}

#[test]
fn rename_job_declares_from_and_to() {
    let (_, fs) = mock();
    let job = RenameJob {
        target: PathBuf::from("C:\\src\\a.txt"),
        new_name: "z.txt".to_string(),
        probe_sources: Vec::new(),
        intent: RenameIntent::NewName,
        fs,
        hwnd: None,
    };
    let s = job.log_subjects().expect("a rename is a recorded subject");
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
        probe_sources: Vec::new(),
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
    let s = job
        .log_subjects()
        .expect("a batch rename is a recorded subject");
    // Items that are not executed (unchanged) are not carried.
    assert_eq!(s.total, 2);
    assert_eq!(s.items[0].name, "a.txt");
    assert_eq!(s.items[0].path, "C:\\src\\a.txt");
    assert_eq!(s.items[0].to.as_deref(), Some("C:\\src\\x.txt"));
    assert_eq!(s.items[1].path, "C:\\src\\b.txt");
    assert_eq!(s.items[1].to.as_deref(), Some("C:\\src\\y.txt"));
}

/// On a cloud with `https://` paths both sides of a rename are listed paths, so that the new one leads
/// to the item (#3483). Fails when: the typed name goes into the path as it is.
#[test]
fn a_rename_on_a_cloud_declares_the_encoded_path() {
    let old = PathBuf::from("https://contoso.sharepoint.com/sites/a/Docs/a%20b.txt");
    let want = "https://contoso.sharepoint.com/sites/a/Docs/my%20%2520.txt";
    let new_name = "my %20.txt";
    let plan = crate::application::batch_rename::build_plan(
        &[(old.clone(), "a b.txt".to_string())],
        &crate::application::batch_rename::FixedStringReplace::new("a b.txt", new_name),
        crate::application::batch_rename::ExtensionScope::FullName,
        &crate::domain::file_system::NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    let batch = BatchRenameJob {
        plan,
        probe_sources: Vec::new(),
        intent: RenameIntent::NewName,
        fs: mock().1,
        hwnd: None,
    };
    let single = RenameJob {
        target: old.clone(),
        new_name: new_name.to_string(),
        probe_sources: Vec::new(),
        intent: RenameIntent::NewName,
        fs: mock().1,
        hwnd: None,
    };
    for subjects in [batch.log_subjects(), single.log_subjects()] {
        let subjects = subjects.expect("a rename is a recorded subject");
        assert_eq!(subjects.items[0].path, old.to_string_lossy());
        assert_eq!(subjects.items[0].to.as_deref(), Some(want));
    }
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
            set_asides: Vec::new(),
            kept_untrashable: 0,
        },
        source_fs: fs.clone(),
        target_fs: fs,
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    };
    let s = job
        .log_subjects()
        .expect("a sync apply is a recorded subject");
    assert_eq!(
        names_and_paths(&s),
        vec![
            ("gone.txt", "C:\\dst\\gone.txt"),
            ("new.txt", "C:\\src\\new.txt")
        ]
    );
    assert_eq!(s.total, 2);
    // So that the write target (the right side, which may be overwritten) can be looked up by
    // destination path, a copy holds a `to` per item (PR review P2. Sync does not build
    // `transfer_undo`, so it cannot be compensated for by re-verifying after completion).
    assert_eq!(s.items[1].to.as_deref(), Some("C:\\dst\\new.txt"));
    assert_eq!(s.items[0].to, None, "a deletion has no target location");
}

/// A copy synced to an ID-based destination (Google Drive) keeps the destination folder's display
/// path, the child's name, and the destination folder's id (PR review P2). If built with `join` →
/// `to_fs_path`, only the child's **name** goes into the id position, and it can no longer be
/// told apart from a sync to a different cloud folder.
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
            set_asides: Vec::new(),
            kept_untrashable: 0,
        },
        source_fs: fs.clone(),
        target_fs: fs,
        hwnd: None,
        timestamp_tolerance: Default::default(),
        virtual_trash: None,
    };
    let s = job
        .log_subjects()
        .expect("a sync apply is a recorded subject");
    let to = s.items[0].to.clone().expect("a copy has a target location");
    assert_ne!(to, "new.txt", "it has become just the child's name");
    assert!(
        to.starts_with("Google Drive/Backup/new.txt"),
        "the destination folder's display path and the child's name are missing: {to}"
    );
    assert!(
        to.contains("12345"),
        "the destination folder's id is missing: {to}"
    );
}

/// Folder creation is recorded with **what was actually created** (PR review P2). The results are
/// `(parent, created item)`, so the default matching does not hit. With the synthesized
/// `{parent}/{name}` left as is, it points to a nonexistent path on an id-based cloud, and to a
/// different existing folder on a local FS where the shell recreated it as `name (2)`.
#[test]
fn created_dir_is_recorded_where_it_was_actually_created() {
    let (_, fs) = mock();
    let job = CreateDirJob {
        parent_path: PathBuf::from("C:\\src"),
        name: "new".to_string(),
        fs,
        hwnd: None,
    };
    let mut s = job
        .log_subjects()
        .expect("a creation is a recorded subject");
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
        "the name stays as declared (not derived from the path)"
    );
}

/// The right of a batch folder creation's results is "the topmost new folder that holds that item",
/// not the landing destination. If the default matching were used, the topmost folder would be
/// written as the target location.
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
    let mut s = job
        .log_subjects()
        .expect("a creation is a recorded subject");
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

/// Read-only jobs are not recorded (no new operation log rows are added).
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
        .expect("the completion notification should carry the subjects declared by the job");
    assert_eq!(s.total, 2);
    assert_eq!(s.destination.as_deref(), Some("C:\\dest"));
}

/// A job canceled while waiting is not executed either, but its subjects are carried in the
/// completion notification (what it was about to do and stopped becomes material for the operation
/// log).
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
        "the preceding job occupies the worker"
    );

    let id = manager.submit(Box::new(copy_job(&fs)));
    manager.request_cancel(id);
    gate.store(true, Ordering::SeqCst);
    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    let (_, res) = completions
        .iter()
        .find(|(op, _)| *op == file_op::COPY_ITEMS)
        .expect("completion of the copy");
    assert_eq!(res, &Err(AppError::OperationCancelled.to_string()));
    // The preceding job (not recorded) comes first, the canceled copy after.
    let carried = notifier.subjects.lock().unwrap();
    assert_eq!(carried.len(), 2);
    assert!(
        carried[0].is_none(),
        "a job that is not recorded gives None"
    );
    assert_eq!(carried[1].as_ref().map(|s| s.total), Some(2));
}

/// If a rename's landing differs from the plan (the collision-avoidance `b (2).txt`, #2353), the
/// recorded target location becomes the results. With the planned value left as is, the operation
/// log would point to **a different existing file** as the "target location" (self-review high).
#[test]
fn rename_records_where_it_actually_landed() {
    let (_, fs) = mock();
    let job = RenameJob {
        target: PathBuf::from("C:\\src\\a.txt"),
        new_name: "b.txt".to_string(),
        probe_sources: Vec::new(),
        intent: RenameIntent::NewName,
        fs,
        hwnd: None,
    };
    let mut s = job.log_subjects().expect("a rename is a recorded subject");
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

/// A new file is numbered to a unique name at run time. The record becomes **what was actually
/// created** — that `run_job` re-verifies with the results is checked through the subjects carried
/// in the completion notification.
#[test]
fn created_file_is_recorded_under_its_actual_name() {
    let (_, fs) = mock();
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.submit(Box::new(CreateFileJob {
        parent_path: PathBuf::from("C:\\src"),
        // The name already exists, so the job numbers it to a different name.
        base_name: "a.txt".to_string(),
        fs,
        hwnd: None,
    }));
    notifier.wait_for_completion(file_op::CREATE_FILE);

    let carried = notifier.subjects.lock().unwrap();
    let s = carried[0]
        .as_ref()
        .expect("a creation is a recorded subject");
    assert_eq!(s.items.len(), 1);
    assert_ne!(
        s.items[0].path, "C:\\src\\a.txt",
        "recorded the planned value (the existing file) as is"
    );
    assert!(
        s.items[0].path.starts_with("C:\\src\\"),
        "the place where it was created is not recorded: {:?}",
        s.items[0]
    );
    assert_eq!(
        std::path::Path::new(&s.items[0].path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some(s.items[0].name.clone())
    );
}
