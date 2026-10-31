//! `ApplyViewPropsJob`, the scan job for applying view settings to a whole subtree (#485).
//!
//! Whether the origin is eligible (`supports_apply_view_props`) looks only at the origin, so the job
//! itself pins down that it does not descend into Shell namespaces that are not file systems (PC
//! and the like) lined up in the middle of the scan (#2298).

use super::super::*;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

fn run(job: &dyn FileJob) -> Result<(), AppError> {
    let token = AtomicBool::new(false);
    let record = |_info: ProgressInfo| {};
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

fn dir_item(name: &str, path: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(path),
        FileType::Directory,
        0,
        None,
        0,
    )
}

/// Even when PC is lined up directly under a Shell that has the FS bit set, such as
/// `shell:Desktop`, it does not descend into PC (descending would scan every drive via the child
/// drives). It descends into the children of real folders as before.
#[test]
fn walk_does_not_descend_into_a_non_filesystem_shell_child() {
    let start = VirtualPath::from_string("shell:Desktop");
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        start.to_fs_path(),
        vec![dir_item("PC", THIS_PC), dir_item("work", r"C:\desk\work")],
    );
    fs.set_directory_listing(
        PathBuf::from(THIS_PC),
        vec![dir_item("Local Disk (C:)", r"C:\")],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\desk\work"), vec![]);

    let collected = Arc::new(Mutex::new(Vec::new()));
    let job = ApplyViewPropsJob {
        start,
        fs: fs.clone(),
        collected: collected.clone(),
    };
    assert!(run(&job).is_ok());

    let keys = collected.lock().unwrap().clone();
    assert_eq!(
        keys,
        vec![VirtualPath::from_string(r"C:\desk\work").to_canonical_url()],
        "PC and its children (drives) are not collected"
    );
}
