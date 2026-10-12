//! 転送後のアクセス権の調整が、ジョブから FS まで届くかの配線テスト（#1583）。
//!
//! **何を DACL に書くか**は `local_filesystem/acl_tests.rs` が実 ACE で測っている。ここで見るのは
//! その手前——ジョブが (1) 設定から解いた指示をそのまま宛先 FS へ渡し、(2) 転送した実績
//! （[`TransferDest`]）を渡し、(3) 返ってきた調整前のアクセス権を Undo 基盤へ運ぶか。
//!
//! この 3 つはどれも DACL を見ても分からない。実 ACE のテストは調整関数を直に呼ぶので、
//! **ジョブが調整を 1 度も呼ばなくても緑のまま**通る。

use super::super::{CopyJob, DuplicateJob, FileJob, JobContext, MoveJob};
use crate::domain::acl::{AclAction, AclSnapshot};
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

/// 調整 1 回ぶんの記録＝`(渡された実績, 渡された指示)`。
type AdjustCall = (Vec<TransferDest>, AclAction);

/// 転送は `MockFileSystem` に任せ、**アクセス権の調整だけ**を記録して答える FS。
///
/// 調整の中身は持たない（DACL を書く真似もしない）——ここで測りたいのは配線だけで、モックに
/// 判断させると被テスト側の呼び出しを外してもモックが肩代わりして緑になる。
struct RecordingAclFs {
    base: MockFileSystem,
    /// 渡された `(実績, 指示)` の記録。**呼ばれなかったこと**も測れるよう、件数ごと持つ。
    calls: Arc<Mutex<Vec<AdjustCall>>>,
    /// 調整の戻り値として返すスナップショット。
    snapshots: Vec<AclSnapshot>,
}

impl RecordingAclFs {
    fn new(snapshots: Vec<AclSnapshot>) -> Self {
        Self {
            // 実宛先を捕捉する側のモック（ローカル FS 相当）。捕捉しない設定のままだと
            // `dests` が常に空になり、「実績を渡しているか」を測れない。
            base: MockFileSystem::new(vec![]).capture_transfer_dests(),
            calls: Arc::new(Mutex::new(Vec::new())),
            snapshots,
        }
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
        self.calls
            .lock()
            .unwrap()
            .push((dests.to_vec(), action.clone()));
        (self.snapshots.clone(), Ok(()))
    }
}

/// 記録用のスナップショット 1 件。
fn snapshot(path: &str) -> AclSnapshot {
    AclSnapshot {
        path: PathBuf::from(path),
        acl: vec![1, 2, 3],
        protected: true,
    }
}

/// ジョブを 1 本走らせ、`(調整の記録, 完了通知へ載った調整前のアクセス権)` を返す。
fn run(
    is_move: bool,
    action: AclAction,
    snapshots: Vec<AclSnapshot>,
) -> (Vec<AdjustCall>, Vec<AclSnapshot>) {
    let fs = Arc::new(RecordingAclFs::new(snapshots));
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
            verify: false,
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
    result.expect("転送");

    let recorded = calls.lock().unwrap().clone();
    let carried = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .map(|u| u.acl_snapshots.clone())
        .unwrap_or_default();
    (recorded, carried)
}

/// 既定（何もしない）のときは **FS を呼ばない**。
///
/// 呼んでも結果は同じだが、判定が「指示が既定か」の 1 か所に無いと、アクセス権を持たない FS の
/// 既定実装まで毎回通ることになる——設定を触っていない利用者の転送に、意味のない一段が挟まる。
#[test]
fn the_default_action_never_reaches_the_filesystem() {
    for is_move in [false, true] {
        let (calls, carried) = run(is_move, AclAction::SystemDefault, vec![snapshot("C:\\x")]);
        assert!(
            calls.is_empty(),
            "is_move={is_move}: 既定なのに FS へ調整を頼んでいる"
        );
        assert!(
            carried.is_empty(),
            "is_move={is_move}: 呼んでいないのに記録が載っている"
        );
    }
}

/// コピーは**設定から解いた指示と、転送した実績**を宛先 FS へ渡す。
#[test]
fn a_copy_hands_the_action_and_the_captured_destinations_to_the_filesystem() {
    let (calls, _) = run(false, AclAction::PreserveFromSource, Vec::new());

    assert_eq!(calls.len(), 1, "調整が 1 度も呼ばれていない");
    let (dests, action) = &calls[0];
    assert_eq!(*action, AclAction::PreserveFromSource, "指示が違う");
    assert_eq!(
        dests,
        &vec![TransferDest {
            src: PathBuf::from("C:\\src\\a.txt"),
            dest: PathBuf::from("C:\\dest\\a.txt"),
            overwrote: false,
        }],
        "転送の実績が渡っていない"
    );
}

/// **コピーは調整前のアクセス権を履歴へ運ばない**。Undo が宛先ごとごみ箱へ送るので、調整も
/// 一緒に消える——運ぶと、消えたはずの宛先へ書き戻そうとする記録が残る。
#[test]
fn a_copy_does_not_carry_the_snapshots_into_the_history() {
    let (calls, carried) = run(
        false,
        AclAction::PreserveFromSource,
        vec![snapshot("C:\\x")],
    );

    assert_eq!(calls.len(), 1, "調整が呼ばれていない（前提が崩れている）");
    assert!(carried.is_empty(), "コピーが調整前の記録を履歴へ運んでいる");
}

/// **移動は調整前のアクセス権を履歴へ運ぶ**。移動は同じオブジェクトの付け替えなので、
/// 戻し転送だけでは権限が戻らない。
#[test]
fn a_move_carries_the_snapshots_into_the_history() {
    let expected = vec![snapshot("C:\\src\\a.txt")];
    let (calls, carried) = run(true, AclAction::ReinheritAtDest, expected.clone());

    assert_eq!(calls.len(), 1, "調整が 1 度も呼ばれていない");
    assert_eq!(calls[0].1, AclAction::ReinheritAtDest, "指示が違う");
    assert_eq!(carried, expected, "調整前の記録が履歴へ運ばれていない");
}

/// 複製も**コピーと同じ指示**を FS へ渡し、作れた生成物を実績として渡す（#1583）。
///
/// 複製先は同じ親フォルダーだが、継承を遮断したフォルダーの遮断が外れるのはコピーと同じ。
/// 「転送」の 2 つだけを配線して複製を取り残すと、同じ事故が 1 経路だけ残る。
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
        fs,
        hwnd: None,
        acl: AclAction::PreserveFromSource,
    }
    .execute(&ctx)
    .expect("複製");

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "複製で調整が呼ばれていない");
    assert_eq!(calls[0].1, AclAction::PreserveFromSource, "指示が違う");
    assert_eq!(
        calls[0].0,
        vec![TransferDest {
            src: PathBuf::from("C:\\dir\\a.txt"),
            dest: PathBuf::from("C:\\dir\\a~1.txt"),
            overwrote: false,
        }],
        "生成物が実績として渡っていない"
    );
}

/// Undo の戻し転送は [`AclAction::Restore`] をそのまま FS へ渡す。**空の書き戻しは呼ばない**。
#[test]
fn a_restoring_move_passes_the_recorded_permissions_through() {
    let recorded = vec![snapshot("C:\\src\\a.txt")];
    let (calls, _) = run(true, AclAction::Restore(recorded.clone()), Vec::new());
    assert_eq!(calls.len(), 1, "書き戻しが FS へ届いていない");
    assert_eq!(calls[0].1, AclAction::Restore(recorded));

    let (empty, _) = run(true, AclAction::Restore(Vec::new()), Vec::new());
    assert!(empty.is_empty(), "書き戻す材料が無いのに FS を呼んでいる");
}
