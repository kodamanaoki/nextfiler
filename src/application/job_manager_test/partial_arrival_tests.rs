//! The tags of a folder that arrived only in part (#3444).
//!
//! A streaming transfer that skips one file reports the folder as `CopiedPartial`. It must stay out
//! of every record that can be undone, and yet the files that did arrive must get the tags of their
//! sources. The job and tag following are run together here, because the fault was between the two:
//! each was right about its own part, and the landing was dropped on the way.

use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferSource, TransferUndoInfo};
use crate::application::tag_follow::{TagFollowPlan, TagSourceKeys, apply_all};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo};
use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::domain::tag::{TagColor, TagId};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Skips `skip.txt`, and keeps the others beside the existing ones.
struct SkipOne;

impl JobUiDelegate for SkipOne {
    fn ask_overwrite(&self, conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        if conflict.name == "skip.txt" {
            OverwriteChoice::Skip
        } else {
            OverwriteChoice::KeepBoth
        }
    }
}

/// The folder `root` with the files `names` and the subfolder `sub` with `deep.txt`.
fn source(root: &Path, names: &[&str]) -> Arc<MockFileSystem> {
    let fs = MockFileSystem::new(vec![]);
    let row = |name: &str, at: PathBuf, kind| FileItem::new(name.to_string(), at, kind, 1, None, 0);
    let sub = root.join("sub");
    fs.mark_as_dir(root.to_path_buf());
    fs.mark_as_dir(sub.clone());
    let mut rows = vec![row("sub", sub.clone(), FileType::Directory)];
    for (i, name) in names.iter().enumerate() {
        // The path of a name that no path can hold.
        let at = if name.contains("..") {
            root.join(format!("bad{i}"))
        } else {
            root.join(name)
        };
        fs.set_read_data(at.clone(), name.as_bytes().to_vec());
        fs.set_item_name(at.clone(), name);
        rows.push(row(name, at, FileType::File));
    }
    fs.set_directory_listing(root.to_path_buf(), rows);
    let deep = sub.join("deep.txt");
    fs.set_read_data(deep.clone(), b"deep".to_vec());
    fs.set_directory_listing(sub, vec![row("deep.txt", deep, FileType::File)]);
    Arc::new(fs)
}

/// One end of a transfer: a folder as a boundary path and as a location.
struct End {
    path: PathBuf,
    at: VirtualPath,
}

impl End {
    fn local(path: &str) -> Self {
        Self {
            path: PathBuf::from(path),
            at: VirtualPath::from_string(path),
        }
    }

    fn sftp(path: &str) -> Self {
        Self {
            path: PathBuf::from(path),
            at: VirtualPath::from_string(&format!("sftp://host{path}")),
        }
    }

    /// The tag key of `names` below the folder.
    fn key(&self, names: &[&str]) -> String {
        names
            .iter()
            .fold(self.at.clone(), |at, name| at.join(name).expect("a name"))
            .to_canonical_url()
    }
}

/// Carries `F` from `from` to `to` and applies its tags. Returns the results and the changes that go
/// into the record.
fn transfer(
    is_move: bool,
    from: &End,
    to: &End,
    src_fs: Arc<MockFileSystem>,
    dest_fs: Arc<MockFileSystem>,
    store: &TagManager,
) -> (TransferUndoInfo, usize) {
    let src_fs: Arc<dyn FileSystem> = src_fs;
    let dest_fs: Arc<dyn FileSystem> = dest_fs;
    let items = vec![TransferSource {
        dest_name: None,
        descend: None,
        subtree: None,
        path: from.path.join("F"),
        name: "F".to_string(),
        fs: src_fs.clone(),
        rel_dir: Vec::new(),
    }];
    let mut keys = TagSourceKeys::default();
    keys.insert(&src_fs, from.path.join("F"), from.key(&["F"]));
    let plan =
        TagFollowPlan::from_transfer_sources(is_move, &items, to.at.clone(), dest_fs.clone(), keys);
    let dest = to.path.clone();
    let job: Box<dyn FileJob> = if is_move {
        Box::new(MoveJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items,
            dest,
            dest_fs,
            hwnd: None,
        })
    } else {
        Box::new(CopyJob {
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items,
            dest,
            dest_fs,
            hwnd: None,
        })
    };
    let progress = |_: ProgressInfo| {};
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &SkipOne,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    // An item that cannot be placed ends the job with a report; only the results matter here.
    let _ = job.execute(&ctx);
    let info = ctx.transfer_undo.borrow().clone().expect("the results");
    let (recorded, _) = plan.resolve_with_spans(store, true, Some(&info));
    let unrecorded = plan.unrecorded_changes(store, Some(&info));
    apply_all(store, &recorded);
    apply_all(store, &unrecorded);
    (info, recorded.len())
}

fn store_with(keys: &[String]) -> (TagManager, Vec<TagId>) {
    let store = TagManager::new();
    let red = vec![store.create("red", TagColor::Red).id];
    for key in keys {
        store.assign_all(key, &red);
    }
    (store, red)
}

/// `F` merges into an existing one that has files named `skip.txt`, `both.txt` and `gone.txt`. The
/// files that arrived get the tags of their sources under the names they arrived with; the existing
/// ones get none, also for `gone.txt`, which has a tag but is no longer at the source. The source keeps
/// its tags, for a move too, and nothing goes into the record. Fails when: the landing is dropped, the
/// tags follow by name alone, or the folder becomes an item that can be undone.
#[test]
fn a_partly_merged_folder_gets_the_tags_of_what_arrived() {
    for (from, to) in [
        (End::local("C:\\src"), End::sftp("/home/d")),
        (End::sftp("/home/s"), End::local("C:\\dest")),
    ] {
        for is_move in [false, true] {
            let src = source(&from.path.join("F"), &["skip.txt", "both.txt", "new.txt"]);
            let there = to.path.join("F");
            let existing = ["skip.txt", "both.txt", "gone.txt"].map(|n| there.join(n));
            let mut paths: Vec<&str> = existing.iter().map(|p| p.to_str().unwrap()).collect();
            paths.push(there.to_str().unwrap());
            let dest = MockFileSystem::new(paths);
            dest.mark_as_dir(there.clone());

            let tagged: Vec<Vec<&str>> = vec![
                vec!["F"],
                vec!["F", "skip.txt"],
                vec!["F", "both.txt"],
                vec!["F", "gone.txt"],
                vec!["F", "new.txt"],
                vec!["F", "sub", "deep.txt"],
            ];
            let keys: Vec<String> = tagged.iter().map(|names| from.key(names)).collect();
            let (store, red) = store_with(&keys);
            let (info, recorded) = transfer(is_move, &from, &to, src, Arc::new(dest), &store);

            let label = format!("is_move={is_move} to={:?}", to.at);
            assert!(info.items.is_empty(), "{label}");
            assert_eq!(recorded, 0, "{label}");
            let arrived: Vec<String> = info.partly_arrived[0]
                .descendants
                .iter()
                .filter_map(|c| Some(c.dest.file_name()?.to_str()?.to_string()))
                .filter(|name| name.starts_with("both"))
                .collect();
            assert_ne!(arrived, ["both.txt"], "{label}");
            for names in [
                vec!["F"],
                vec!["F", arrived[0].as_str()],
                vec!["F", "new.txt"],
                vec!["F", "sub", "deep.txt"],
            ] {
                assert_eq!(
                    store.assigned_ids(&to.key(&names)),
                    red,
                    "{label} {names:?}"
                );
            }
            for name in ["skip.txt", "both.txt", "gone.txt"] {
                let key = to.key(&["F", name]);
                assert!(store.assigned_ids(&key).is_empty(), "{label} {name}");
            }
            for key in &keys {
                assert_eq!(store.assigned_ids(key), red, "{label} {key}");
            }
        }
    }
}

/// `F` is created at the destination, and one file has a name that cannot be placed there. The others
/// get their tags. Fails when: only a merged folder is handed over.
#[test]
fn a_partly_created_folder_gets_the_tags_of_what_arrived() {
    for is_move in [false, true] {
        let (from, to) = (End::local("C:\\src"), End::sftp("/home/d"));
        let src = source(&from.path.join("F"), &["..\\x", "new.txt"]);
        let keys = [from.key(&["F", "new.txt"]), from.key(&["F", "bad1"])];
        let (store, red) = store_with(&keys);
        let dest = Arc::new(MockFileSystem::new(vec![]));
        let (info, _) = transfer(is_move, &from, &to, src, dest, &store);
        assert!(!info.partly_arrived[0].merged);
        assert!(info.partly_arrived[0].descendants.is_empty());
        assert_eq!(store.assigned_ids(&to.key(&["F", "new.txt"])), red);
        assert_eq!(store.assigned_ids(&keys[0]), red, "is_move={is_move}");
    }
}
