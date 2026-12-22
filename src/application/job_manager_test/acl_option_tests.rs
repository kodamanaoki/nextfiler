//! Wiring test: does the post-transfer access-rights adjustment reach the FS from the job (#1583)?
//!
//! **What gets written to the DACL** is measured with real ACEs by `local_filesystem/acl_tests.rs`.
//! What is checked here is the step before that: does the job (1) pass the instruction resolved
//! from the settings to the destination FS as is, (2) pass the transfer results
//! ([`TransferDest`]), and (3) carry the returned pre-adjustment access rights to the Undo
//! infrastructure?
//!
//! None of these three can be seen by looking at the DACL. The real-ACE tests call the adjustment
//! function directly, so they **stay green even if the job never calls the adjustment once**.

use super::super::{CopyJob, DuplicateJob, FileJob, JobContext, MoveJob};
use crate::domain::acl::{AclAction, AclCarry, AclSnapshot};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ListingSink, ProgressInfo, TransferDest, TransferSource, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// Record of one adjustment = `(results passed, instruction passed)`.
type AdjustCall = (Vec<TransferDest>, AclAction);

/// An FS that leaves transfers to `MockFileSystem` and records and answers **only the access-rights
/// adjustment**.
///
/// It holds no adjustment logic (it does not pretend to write a DACL) — only the wiring is being
/// measured here, and if the mock made decisions, it would cover for a removed call on the side
/// under test and the test would stay green.
struct RecordingAclFs {
    base: MockFileSystem,
    /// Record of the `(results, instruction)` passed. It holds the count too, so that **not being
    /// called** can also be measured.
    calls: Arc<Mutex<Vec<AdjustCall>>>,
    /// The snapshots returned as the adjustment's return value.
    snapshots: Vec<AclSnapshot>,
    /// The order of the steps that touch the sources or the permissions (`"capture"`, `"copy"`,
    /// `"move"`, `"adjust"`; #2970). A capture after the transfer would read a source the shell's
    /// move has already deleted, so **when** it is called is what is measured.
    events: Arc<Mutex<Vec<&'static str>>>,
    /// The snapshots returned by the pre-transfer capture (#2970).
    captured: AclCarry,
    /// The answer of `native_move_rewrites_data`: `true` routes a verified move to the copy ->
    /// compare -> delete route (#2621).
    rewrites_on_move: bool,
    /// The `copies` argument of each `capture_transfer_acl` call (#2970).
    capture_copies: Arc<Mutex<Vec<bool>>>,
}

impl RecordingAclFs {
    fn new(snapshots: Vec<AclSnapshot>) -> Self {
        Self {
            // A mock on the side that captures the actual destination (equivalent to the local FS).
            // Left in the non-capturing setting, `dests` would always be empty and "are the results
            // passed?" could not be measured.
            base: MockFileSystem::new(vec![]).capture_transfer_dests(),
            calls: Arc::new(Mutex::new(Vec::new())),
            snapshots,
            events: Arc::new(Mutex::new(Vec::new())),
            captured: AclCarry::default(),
            rewrites_on_move: false,
            capture_copies: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn event(&self, name: &'static str) {
        self.events.lock().unwrap().push(name);
    }
}

impl FileSystem for RecordingAclFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.base.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.base.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.base.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for RecordingAclFs {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.base.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.base.create_file(parent_path, base_name, owner)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.base.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.base
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.base
            .delete_items_permanently(paths, names, owner, progress, cancel)
    }
    #[allow(clippy::too_many_arguments)]
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.event("copy");
        self.base.copy_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.event("move");
        self.base.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.base
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.base
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.base.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.base.open_write(path, size_hint, progress, cancel)
    }

    fn adjust_transfer_acl(
        &self,
        dests: &[TransferDest],
        action: &AclAction,
    ) -> (Vec<AclSnapshot>, Result<(), AppError>) {
        self.event("adjust");
        self.calls
            .lock()
            .unwrap()
            .push((dests.to_vec(), action.clone()));
        (self.snapshots.clone(), Ok(()))
    }

    fn capture_transfer_acl(&self, _srcs: &[PathBuf], _dest: &Path, copies: bool) -> AclCarry {
        self.event("capture");
        self.capture_copies.lock().unwrap().push(copies);
        self.captured.clone()
    }

    fn native_move_rewrites_data(&self, _srcs: &[PathBuf], _dest: &Path) -> bool {
        self.rewrites_on_move
    }
}

/// One snapshot for recording.
fn snapshot(path: &str) -> AclSnapshot {
    AclSnapshot {
        path: PathBuf::from(path),
        acl: vec![1, 2, 3],
        protected: true,
    }
}

/// Runs one job and returns `(adjustment records, pre-adjustment access rights carried in the
/// completion notification)`.
fn run(
    is_move: bool,
    action: AclAction,
    snapshots: Vec<AclSnapshot>,
) -> (Vec<AdjustCall>, Vec<AclSnapshot>) {
    run_with(RecordingAclFs::new(snapshots), is_move, false, action)
}

/// [`run`] with a prepared FS and the move's `verify` (#2970: the capture answer and the verified
/// route are set on the FS).
fn run_with(
    fs: RecordingAclFs,
    is_move: bool,
    verify: bool,
    action: AclAction,
) -> (Vec<AdjustCall>, Vec<AclSnapshot>) {
    let fs = Arc::new(fs);
    let calls = fs.calls.clone();
    let fs: Arc<dyn FileSystem> = fs;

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
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\a.txt")],
        Vec::new(),
        &fs.clone(),
    );
    let dest = PathBuf::from("C:\\dest");
    let result = if is_move {
        MoveJob {
            probe_sources: Vec::new(),
            verify,
            items,
            dest,
            dest_fs: fs.clone(),
            hwnd: None,
            acl: action,
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
        }
        .execute(&ctx)
    } else {
        CopyJob {
            probe_sources: Vec::new(),
            items,
            dest,
            dest_fs: fs.clone(),
            hwnd: None,
            acl: action,
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            verify: false,
        }
        .execute(&ctx)
    };
    result.expect("transfer");

    let recorded = calls.lock().unwrap().clone();
    let carried = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .map(|u| u.acl_snapshots.clone())
        .unwrap_or_default();
    (recorded, carried)
}

/// With the default (do nothing), **the FS is not called**.
///
/// The result would be the same if it were called, but unless the decision lives in one place —
/// "is the instruction the default?" — even the default implementation of an FS that has no access
/// rights would be reached every time: a meaningless extra step would be inserted into the
/// transfers of users who never touched the setting.
#[test]
fn the_default_action_never_reaches_the_filesystem() {
    for is_move in [false, true] {
        let (calls, carried) = run(is_move, AclAction::SystemDefault, vec![snapshot("C:\\x")]);
        assert!(
            calls.is_empty(),
            "is_move={is_move}: asked the FS to adjust although the action is the default"
        );
        assert!(
            carried.is_empty(),
            "is_move={is_move}: a record is carried although the FS was not called"
        );
    }
}

/// A copy passes **the instruction resolved from the settings and the transfer results** to the
/// destination FS.
#[test]
fn a_copy_hands_the_action_and_the_captured_destinations_to_the_filesystem() {
    let (calls, _) = run(false, AclAction::PreserveFromSource, Vec::new());

    assert_eq!(calls.len(), 1, "the adjustment was never called");
    let (dests, action) = &calls[0];
    assert_eq!(*action, AclAction::PreserveFromSource, "wrong instruction");
    assert_eq!(
        dests,
        &vec![TransferDest {
            src: PathBuf::from("C:\\src\\a.txt"),
            dest: PathBuf::from("C:\\dest\\a.txt"),
            overwrote: false,
        }],
        "the transfer results were not passed"
    );
}

/// **A copy does not carry the pre-adjustment access rights into the history.** Undo sends the
/// destination to the Recycle Bin as a whole, so the adjustment disappears with it — if they were
/// carried, a record would remain that tries to write back to a destination that should be gone.
#[test]
fn a_copy_does_not_carry_the_snapshots_into_the_history() {
    let (calls, carried) = run(
        false,
        AclAction::PreserveFromSource,
        vec![snapshot("C:\\x")],
    );

    assert_eq!(
        calls.len(),
        1,
        "the adjustment was not called (premise broken)"
    );
    assert!(
        carried.is_empty(),
        "the copy carried pre-adjustment records into the history"
    );
}

/// **A move carries the pre-adjustment access rights into the history.** A move re-attaches the
/// same object, so the permissions are not restored by the reverse transfer alone.
#[test]
fn a_move_carries_the_snapshots_into_the_history() {
    let expected = vec![snapshot("C:\\src\\a.txt")];
    let (calls, carried) = run(true, AclAction::ReinheritAtDest, expected.clone());

    assert_eq!(calls.len(), 1, "the adjustment was never called");
    assert_eq!(calls[0].1, AclAction::ReinheritAtDest, "wrong instruction");
    assert_eq!(
        carried, expected,
        "the pre-adjustment records were not carried into the history"
    );
}

/// A duplicate also passes **the same instruction as a copy** to the FS, and passes the created
/// items as the results (#1583).
///
/// The duplicate lands in the same parent folder, but a folder with inheritance blocked loses that
/// block just as with a copy. If only the two "transfer" paths are wired and the duplicate is left
/// behind, the same accident remains on one route.
#[test]
fn a_duplicate_hands_the_copy_action_and_its_created_items_to_the_filesystem() {
    let fs = Arc::new(RecordingAclFs::new(Vec::new()));
    let calls = fs.calls.clone();
    let fs: Arc<dyn FileSystem> = fs;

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
    DuplicateJob {
        items: vec![crate::application::job_manager::DuplicateItem {
            source: PathBuf::from("C:\\dir\\a.txt"),
            new_name: "a~1.txt".to_string(),
            display_name: "a.txt".to_string(),
            dest_dir: crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(
                "C:\\dir",
            )),
        }],
        probe_sources: Vec::new(),
        fs,
        hwnd: None,
        acl: AclAction::PreserveFromSource,
    }
    .execute(&ctx)
    .expect("duplicate");

    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        1,
        "the adjustment was not called for the duplicate"
    );
    assert_eq!(
        calls[0].1,
        AclAction::PreserveFromSource,
        "wrong instruction"
    );
    assert_eq!(
        calls[0].0,
        vec![TransferDest {
            src: PathBuf::from("C:\\dir\\a.txt"),
            dest: PathBuf::from("C:\\dir\\a~1.txt"),
            overwrote: false,
        }],
        "the created items were not passed as the results"
    );
}

/// The reverse transfer of Undo passes [`AclAction::Restore`] to the FS as is. **An empty
/// write-back is not called.**
#[test]
fn a_restoring_move_passes_the_recorded_permissions_through() {
    let recorded = vec![snapshot("C:\\src\\a.txt")];
    let (calls, _) = run(true, AclAction::Restore(recorded.clone()), Vec::new());
    assert_eq!(calls.len(), 1, "the write-back did not reach the FS");
    assert_eq!(calls[0].1, AclAction::Restore(recorded));

    let (empty, _) = run(true, AclAction::Restore(Vec::new()), Vec::new());
    assert!(
        empty.is_empty(),
        "called the FS although there is nothing to write back"
    );
}

/// `move_acl = "preserve"` (#2970): **both move routes capture the sources' permissions before the
/// transfer** and hand exactly that capture to the adjustment as [`AclAction::Carry`].
///
/// The shell's own move (`verify = false`) has deleted the source by the time it returns, so a
/// capture after the transfer would read nothing; the verified move (`verify = true`, copy ->
/// compare -> delete) goes through the same capture so that the two routes write the same
/// material. Each route has its own call site, so each is measured.
#[test]
fn a_preserving_move_captures_before_the_transfer_and_hands_the_capture_over() {
    for verify in [false, true] {
        // One readable source and one unreadable one: both must reach the adjustment untouched.
        let captured = AclCarry {
            snapshots: vec![snapshot("C:\\src\\a.txt")],
            unreadable: vec![PathBuf::from("C:\\src\\locked.txt")],
        };
        let mut fs = RecordingAclFs::new(captured.snapshots.clone());
        fs.captured = captured.clone();
        fs.rewrites_on_move = verify;
        let events = fs.events.clone();
        let capture_copies = fs.capture_copies.clone();

        let (calls, carried) = run_with(fs, true, verify, AclAction::PreserveAcrossVolumes);

        assert_eq!(
            *capture_copies.lock().unwrap(),
            vec![verify],
            "verify={verify}: the capture was not told whether the transfer copies"
        );

        let events = events.lock().unwrap().clone();
        let transfer = if verify { "copy" } else { "move" };
        let at = |name: &str| events.iter().position(|e| *e == name);
        let (Some(capture), Some(transferred)) = (at("capture"), at(transfer)) else {
            panic!("verify={verify}: the capture or the transfer was not called: {events:?}");
        };
        assert!(
            capture < transferred,
            "verify={verify}: the permissions were captured after the transfer: {events:?}"
        );
        assert_eq!(
            calls.len(),
            1,
            "verify={verify}: the adjustment was never called"
        );
        assert_eq!(
            calls[0].1,
            AclAction::Carry(captured.clone()),
            "verify={verify}: the capture was not handed to the adjustment"
        );
        assert_eq!(
            carried, captured.snapshots,
            "verify={verify}: the records were not carried into the history"
        );
    }
}

/// Only the intent of `move_acl = "preserve"` captures (#2970). Copy, the default move,
/// `"reinherit"` and Undo's write-back must not read the sources' permissions — the capture is
/// the only new step these transfers would otherwise all pay for.
#[test]
fn other_actions_never_capture() {
    let cases = [
        (true, AclAction::SystemDefault),
        (true, AclAction::ReinheritAtDest),
        (true, AclAction::Restore(vec![snapshot("C:\\src\\a.txt")])),
        (false, AclAction::PreserveFromSource),
    ];
    for (is_move, action) in cases {
        let fs = RecordingAclFs::new(Vec::new());
        let events = fs.events.clone();
        run_with(fs, is_move, false, action.clone());
        assert!(
            !events.lock().unwrap().contains(&"capture"),
            "is_move={is_move} {action:?}: the sources' permissions were captured"
        );
    }
}
