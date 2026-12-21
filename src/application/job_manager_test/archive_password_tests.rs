//! Wiring of `JobContext::archive_password` (#2187 M2).
//!
//! Checks three things: `CopyJob` (the streaming arm) builds the key source from
//! `ctx.archive_password` and passes it to `cross_fs_copy_items`; the route where
//! `ctx.archive_password` is `None` does not prompt; and `JobManager` puts the custodian it was
//! given at construction into `JobContext` as is.

use super::super::{CopyJob, FileJob, JobContext, JobManager};
use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_identity::ArchiveIdentity;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, ListingSink, PasswordSource, ProgressInfo, TransferSource,
};
use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CapturingFileOperationNotifier, MockFileSystem};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Mock of the source FS. It holds just one item, `a.txt`, and `open_read` always demands a key
/// (the key is obtained through the given source only when going via `open_read_with_password`).
struct KeyedSourceFs {
    /// Whether the `source` passed to `open_read_with_password` was `Some` (one element per call).
    seen_source: Mutex<Vec<bool>>,
}

impl KeyedSourceFs {
    fn new() -> Self {
        Self {
            seen_source: Mutex::new(Vec::new()),
        }
    }
}

impl FileSystem for KeyedSourceFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        sink.push_batch(vec![FileItem::new(
            "a.txt".to_string(),
            path.join("a.txt"),
            FileType::File,
            6,
            None,
            0,
        )]);
        Ok(())
    }

    fn exists(&self, _path: &Path) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        Ok(FileItem::new(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path.to_path_buf(),
            FileType::File,
            6,
            None,
            0,
        ))
    }

    fn open_read(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Err(AppError::ArchivePasswordRequired("a.zip".to_string()))
    }

    fn open_read_with_password(
        &self,
        path: &Path,
        source: PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.seen_source.lock().unwrap().push(source.is_some());
        let Some(source) = source else {
            return self.open_read(path);
        };
        match source.password(Path::new("a.zip"), false) {
            Some(password) if password == "k" => {
                source.accept(Path::new("a.zip"), &password);
                Ok(Box::new(Cursor::new(b"secret".to_vec())))
            }
            _ => Err(AppError::ArchivePasswordRequired("a.zip".to_string())),
        }
    }
}

/// A `JobUiDelegate` that always answers `"k"` (it counts how many times it was called).
#[derive(Default)]
struct AnswerK {
    calls: AtomicUsize,
}

impl JobUiDelegate for AnswerK {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        OverwriteChoice::Overwrite
    }

    fn ask_archive_password(&self, _archive_name: &str, _retry: bool) -> Option<String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Some("k".to_string())
    }
}

/// Directly runs one `CopyJob` against a `JobContext` built with the specified `archive_password`.
fn run_copy(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    ui: &dyn JobUiDelegate,
    archive_password: Option<&ArchivePassword>,
) -> Result<(), AppError> {
    let job = CopyJob {
        probe_sources: Vec::new(),
        items: TransferSource::all_from(
            vec![PathBuf::from("C:\\archive\\a.txt")],
            vec!["a.txt".to_string()],
            &src_fs,
        ),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui,
        archive_password,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

#[test]
fn copy_job_hands_password_source_built_from_ctx_to_the_source_fs() {
    let src_fs = Arc::new(KeyedSourceFs::new());
    let src_fs_dyn: Arc<dyn FileSystem> = src_fs.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let store = ArchivePassword::new();
    let ui = AnswerK::default();

    let result = run_copy(src_fs_dyn, dest_fs, &ui, Some(&store));

    assert!(
        result.is_ok(),
        "should succeed once the key passes: {:?}",
        result
    );
    assert_eq!(
        *src_fs.seen_source.lock().unwrap(),
        vec![true],
        "the key source must be passed when ctx.archive_password is Some"
    );
    assert_eq!(
        ui.calls.load(Ordering::Relaxed),
        1,
        "prompts only once (the remembered key is reused)"
    );
    assert_eq!(
        store.password_for_identity(&ArchiveIdentity::physical(PathBuf::from("a.zip"))),
        Some("k".to_string()),
        "the key that passed must remain in the custodian"
    );
}

#[test]
fn copy_job_without_store_does_not_ask() {
    let src_fs = Arc::new(KeyedSourceFs::new());
    let src_fs_dyn: Arc<dyn FileSystem> = src_fs.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let ui = AnswerK::default();

    let result = run_copy(src_fs_dyn, dest_fs, &ui, None);

    assert!(
        matches!(result, Err(AppError::ArchivePasswordRequired(_))),
        "must fail without prompting when there is no key source: {:?}",
        result
    );
    assert_eq!(
        *src_fs.seen_source.lock().unwrap(),
        vec![false],
        "the key source must not be passed when ctx.archive_password is None"
    );
    assert_eq!(
        ui.calls.load(Ordering::Relaxed),
        0,
        "must not prompt on a route that has no key source"
    );
}

#[test]
fn job_manager_provides_the_store_it_was_built_with() {
    /// A job that only notes the address of `ctx.archive_password` seen at the moment of `execute`.
    struct CaptureCtxJob {
        seen: Arc<Mutex<Option<usize>>>,
    }
    impl FileJob for CaptureCtxJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::COPY_ITEMS
        }
        fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
            *self.seen.lock().unwrap() = ctx
                .archive_password
                .map(|store| store as *const ArchivePassword as usize);
            Ok(())
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let store = Arc::new(ArchivePassword::new());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let manager = JobManager::new_with_ui_delegate(
        notifier.clone(),
        Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
        Arc::new(super::super::NoopListDirectoryNotifier),
        Arc::new(super::super::NoopTreeExpansionNotifier),
        Arc::new(super::super::NoopRoleResolvedNotifier),
        Arc::new(super::super::NoopSortDoneNotifier),
        Arc::new(super::super::NoopPreviewReadyNotifier),
        Arc::new(super::super::NoopShortcutResolvedNotifier),
        Arc::new(super::super::NoopDuplicateNameResolvedNotifier),
        Arc::new(super::super::NoopFolderSizeNotifier),
        store.clone(),
    );

    let recorded: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    manager.submit(Box::new(CaptureCtxJob {
        seen: recorded.clone(),
    }));
    notifier.wait_for_completion(crate::application::job_manager::file_op::COPY_ITEMS);

    let recorded_addr = recorded
        .lock()
        .unwrap()
        .expect("run_job should pass archive_password as Some");
    assert_eq!(
        recorded_addr,
        Arc::as_ptr(&store) as usize,
        "JobManager must put the contents of the Arc given at construction into JobContext as is"
    );
}

/// The fetch for the diff tool (#1382) likewise builds the key source from
/// `ctx.archive_password` and passes it, just as a copy does. With plain `open_read`, comparing an
/// encrypted entry fails without ever prompting.
#[test]
fn diff_fetch_job_asks_for_the_archive_password() {
    use super::super::{DiffFetchJob, DiffFetchTarget, FetchPurpose};

    let src_fs = Arc::new(KeyedSourceFs::new());
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("session").join("left").join("a.txt");
    let job = DiffFetchJob {
        targets: vec![DiffFetchTarget {
            fs: src_fs.clone(),
            path: PathBuf::from("C:\\archive.zip\\a.txt"),
            name: "a.txt".to_string(),
            size: 6,
            dest: dest.clone(),
            digest: None,
        }],
        purpose: FetchPurpose::Diff,
    };
    let store = ArchivePassword::new();
    let ui = AnswerK::default();
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: Some(&store),
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };

    let result = job.execute(&ctx);

    assert!(
        result.is_ok(),
        "should be fetched once the key passes: {result:?}"
    );
    assert_eq!(
        *src_fs.seen_source.lock().unwrap(),
        vec![true],
        "the fetch must read with the key source passed"
    );
    assert_eq!(ui.calls.load(Ordering::Relaxed), 1);
    assert_eq!(std::fs::read(&dest).unwrap(), b"secret");
    let mut permissions = std::fs::metadata(&dest).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&dest, permissions).unwrap();
}
