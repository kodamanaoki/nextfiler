//! The tags below a renamed folder whose files are gone, for example to the Recycle Bin (#3476): the
//! key stays where restoring the file brings it back. The results come from real jobs.

use super::super::{BatchRenameJob, FileJob, JobContext, JobId, RenameJob, TransferUndoInfo};
use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
use crate::application::tag_follow::{TagFollowPlan, apply_all};
use crate::application::tag_manager::TagManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, RenameIntent};
use crate::domain::fs_boundary_path::renamed_path;
use crate::domain::tag::{TagColor, TagId};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::local_filesystem::query::set_case_sensitive;
use crate::tests::mocks::MockFileSystem;
use crate::tests::mocks::file_system_mock::CallLog;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn key(path: &Path) -> String {
    VirtualPath::from_string(path.to_str().unwrap()).to_canonical_url()
}

fn store_with(keys: &[String]) -> (TagManager, Vec<TagId>) {
    let store = TagManager::new();
    let red = vec![store.create("red", TagColor::Red).id];
    for key in keys {
        store.assign_all(key, &red);
    }
    (store, red)
}

/// An item to rename: the folder, its tag key and its new name.
type Item = (PathBuf, String, &'static str);

/// Renames `items` as a batch, or the only one by itself, and applies the tags that the results give.
/// `on_progress` runs on each progress report of a batch and cancels the job when it returns true.
fn rename(
    batch: bool,
    items: &[Item],
    fs: &Arc<dyn FileSystem>,
    store: &TagManager,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn() -> bool + Sync),
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    // The shell needs COM, which the job manager starts on its worker thread.
    let _com = ComScope::new();
    let (plan, job): (TagFollowPlan, Box<dyn FileJob>) = if batch {
        let plan = TagFollowPlan::BatchRename {
            sources: items
                .iter()
                .map(|(path, key, _)| (path.clone(), key.clone()))
                .collect(),
        };
        let entries = items
            .iter()
            .map(|(path, _, new)| RenamePlanEntry {
                old_path: path.clone(),
                old_name: path.file_name().unwrap().to_str().unwrap().to_string(),
                new_name: new.to_string(),
                // As `batch_rename::build_plan` does.
                new_path: renamed_path(path, new),
                status: EntryStatus::Ok,
            })
            .collect();
        let job = BatchRenameJob {
            plan: RenamePlan { entries },
            probe_sources: plan.source_probes(store),
            intent: RenameIntent::NewName,
            fs: fs.clone(),
            hwnd: None,
        };
        (plan, Box::new(job))
    } else {
        let [(path, key, new)] = items else {
            panic!("one item");
        };
        let plan = TagFollowPlan::Rename {
            path: path.clone(),
            key: key.clone(),
            new_name: new.to_string(),
        };
        let job = RenameJob {
            target: path.clone(),
            new_name: new.to_string(),
            probe_sources: plan.source_probes(store),
            intent: RenameIntent::NewName,
            fs: fs.clone(),
            hwnd: None,
        };
        (plan, Box::new(job))
    };
    let progress = |_: ProgressInfo| {
        if on_progress() {
            cancel.store(true, Ordering::SeqCst);
        }
    };
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress: &progress,
        cancellation_token: cancel,
        ui: &crate::domain::job_ui::NoopJobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let info = ctx.transfer_undo.borrow().clone();
    let (changes, _) = plan.resolve_with_spans(store, result.is_ok(), info.as_ref());
    apply_all(store, &changes);
    (result, info)
}

/// [`rename`] of one local folder, which must succeed.
fn rename_local(batch: bool, folder: &Path, new: &'static str, store: &TagManager) {
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let item = (folder.to_path_buf(), key(folder), new);
    let free = AtomicBool::new(false);
    let (result, _) = rename(batch, &[item], &fs, store, &free, &|| false);
    result.expect("rename");
}

fn sorted(mut keys: Vec<String>) -> Vec<String> {
    keys.sort();
    keys
}

/// The reproduction of the Issue: `gone.txt` and the folder `box` were sent to the Recycle Bin before
/// `F` is renamed. Their keys stay, and only `here.txt` takes its tag along. Fails when: the gone files
/// are not asked about or not read, or what was below a gone folder is not left out with it.
#[test]
fn a_rename_leaves_the_tag_of_a_gone_file_at_its_key() {
    for batch in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str| dir.path().join(rel);
        std::fs::create_dir(at("F")).unwrap();
        std::fs::write(at(r"F\here.txt"), "h").unwrap();
        let tagged = [r"F\gone.txt", r"F\box", r"F\box\in.txt", r"F\here.txt", "F"];
        let (store, red) = store_with(&tagged.map(|rel| key(&at(rel))));
        rename_local(batch, &at("F"), "G", &store);

        assert!(at(r"G\here.txt").exists(), "batch={batch}");
        let want = [r"F\gone.txt", r"F\box", r"F\box\in.txt", r"G\here.txt", "G"];
        let want = sorted(want.map(|rel| key(&at(rel))).into());
        assert_eq!(sorted(store.assigned_keys()), want, "batch={batch}");
        assert!(want.iter().all(|key| store.assigned_ids(key) == red));
    }
}

/// A change of letter case only (the owner's decision): in an ordinary folder the old path leads to the
/// renamed folder, so a restored file is listed there with the new spelling and must have its tag. In a
/// folder that tells names apart by case, `f` is another place, and the key stays. Fails when: the
/// exception is dropped, or made without asking for the rule of the folder.
#[test]
fn a_rename_only_in_case_moves_the_tag_of_a_gone_file_unless_case_matters() {
    for batch in [false, true] {
        for exact in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let top = dir.path().join("top");
            std::fs::create_dir(&top).unwrap();
            if exact && !set_case_sensitive(&top, true) {
                eprintln!("skipped: cannot set the case-sensitive attribute here");
                continue;
            }
            std::fs::create_dir(top.join("F")).unwrap();
            let gone = top.join(r"F\gone.txt");
            let (store, _) = store_with(&[key(&gone)]);
            rename_local(batch, &top.join("F"), "f", &store);

            // What restoring it to its old path does.
            std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
            std::fs::write(&gone, "back").unwrap();
            let folders: Vec<PathBuf> = std::fs::read_dir(&top)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(folders.len(), if exact { 2 } else { 1 }, "batch={batch}");
            let listed: Vec<String> = folders
                .iter()
                .flat_map(|folder| std::fs::read_dir(folder).unwrap())
                .map(|entry| key(&entry.unwrap().path()))
                .collect();
            assert_eq!(store.assigned_keys(), listed, "batch={batch} exact={exact}");
        }
    }
}

/// The same on a cloud that ignores case (OneDrive, SharePoint, Dropbox). Its listed paths are encoded,
/// and the new path of a batch has a `\`, so the paths as a whole do not compare equal. `other` is no
/// change of case, and its key stays. Fails when: the paths are compared and not the names, or the
/// listed name is not decoded.
#[test]
fn a_rename_only_in_case_on_a_cloud_moves_the_tag_of_a_gone_file() {
    let docs = "https://contoso.sharepoint.com/sites/a/Shared%20Documents";
    for batch in [false, true] {
        for (old, new, moves) in [
            ("Photo", "photo", true),
            ("My%20Photo", "my photo", true),
            ("%C3%84rzte%2B", "\u{e4}rzte+", true),
            ("My%20Photo", "other", false),
        ] {
            let folder = PathBuf::from(format!("{docs}/{old}"));
            let gone = key(Path::new(&format!("{docs}/{old}/gone.txt")));
            let (store, red) = store_with(std::slice::from_ref(&gone));
            let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let items = [(folder.clone(), key(&folder), new)];
            let free = AtomicBool::new(false);
            let (result, _) = rename(batch, &items, &cloud, &store, &free, &|| false);
            result.expect("rename");
            let encoded = urlencoding::encode(new).into_owned();
            let want = if moves {
                key(Path::new(&format!("{docs}/{encoded}/gone.txt")))
            } else {
                gone
            };
            assert_eq!(store.assigned_keys().join("|"), want, "batch={batch} {old}");
            assert_eq!(store.assigned_ids(&want), red);
        }
    }
}

/// After the rename a cloud is asked about the new path in the form of its listing, with the typed name
/// encoded. `G%20X` is a name of its own, not the neighbour `G X`, which has a `gone.txt`; and a file
/// restored in time is found below `My New`. Fails when: the typed name goes into the path as it is.
#[test]
fn a_rename_on_a_cloud_looks_for_the_file_under_the_encoded_name() {
    let docs = "https://contoso.sharepoint.com/sites/a/Shared%20Documents";
    for batch in [false, true] {
        for (new, there, want) in [
            ("G%20X", "G%20X/gone.txt", "F/gone.txt"),
            ("My New", "My%20New/gone.txt", "My%20New/gone.txt"),
        ] {
            let folder = PathBuf::from(format!("{docs}/F"));
            let gone = key(Path::new(&format!("{docs}/F/gone.txt")));
            let (store, _) = store_with(&[gone]);
            let there = format!("{docs}/{there}");
            let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![there.as_str()]));
            let items = [(folder.clone(), key(&folder), new)];
            let free = AtomicBool::new(false);
            let (result, _) = rename(batch, &items, &cloud, &store, &free, &|| false);
            result.expect("rename");
            let want = key(Path::new(&format!("{docs}/{want}")));
            assert_eq!(store.assigned_keys().join("|"), want, "batch={batch} {new}");
        }
    }
}

/// The tags follow a rename on a cloud whose paths are encoded, to the key of the listed path (#3483).
/// Fails when: the encoded name in the planned path is encoded once more for the key.
#[test]
fn a_rename_on_a_cloud_moves_the_tag_to_the_key_of_the_listed_path() {
    let docs = "https://contoso.sharepoint.com/sites/a/Shared%20Documents";
    for batch in [false, true] {
        for (new, listed) in [
            ("my file.txt", "my%20file.txt"),
            ("my%20file.txt", "my%2520file.txt"),
            ("報告#1.txt", "%E5%A0%B1%E5%91%8A%231.txt"),
        ] {
            let file = PathBuf::from(format!("{docs}/a%20b.txt"));
            let (store, _) = store_with(&[key(&file)]);
            let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let items = [(file.clone(), key(&file), new)];
            let free = AtomicBool::new(false);
            let (result, _) = rename(batch, &items, &cloud, &store, &free, &|| false);
            result.expect("rename");
            let want = key(Path::new(&format!("{docs}/{listed}")));
            assert_eq!(store.assigned_keys(), [want], "batch={batch} {new}");
        }
    }
}

/// `back.txt` is not there when the job asks, and is restored before the folder is renamed: it goes with
/// the folder, and its tag too, also when the job is canceled right after. `gone.txt` stays away. Fails
/// when: the renamed folder is not looked at afterwards, or not after a cancellation.
#[test]
fn a_file_restored_before_its_folder_is_renamed_keeps_its_tag() {
    for canceled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str| dir.path().join(rel);
        std::fs::create_dir(at("F")).unwrap();
        let (store, _) = store_with(&[key(&at(r"F\back.txt")), key(&at(r"F\gone.txt"))]);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let cancel = AtomicBool::new(false);
        // The first report comes after the question and before the rename.
        let restored = AtomicBool::new(false);
        let on_progress = || {
            if !restored.swap(true, Ordering::SeqCst) {
                std::fs::write(at(r"F\back.txt"), "back").unwrap();
            }
            canceled && !at("F").exists()
        };
        let items = [(at("F"), key(&at("F")), "G")];
        let _ = rename(true, &items, &fs, &store, &cancel, &on_progress);

        assert!(at(r"G\back.txt").exists(), "canceled={canceled}");
        assert_eq!(cancel.load(Ordering::SeqCst), canceled);
        let want = sorted(vec![key(&at(r"F\gone.txt")), key(&at(r"G\back.txt"))]);
        assert_eq!(sorted(store.assigned_keys()), want, "canceled={canceled}");
    }
}

/// In a folder that tells names apart by case, `a.txt` is gone and its twin `A.txt` is there: only the
/// twin takes its tag along. Fails when: the gone file is matched with case folded, or the rule of the
/// folder is asked for after the rename took it away.
#[test]
fn a_rename_tells_a_gone_file_from_its_case_twin() {
    for batch in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str| dir.path().join(rel);
        std::fs::create_dir(at("F")).unwrap();
        if !set_case_sensitive(&at("F"), true) {
            eprintln!("skipped: cannot set the case-sensitive attribute here");
            return;
        }
        std::fs::write(at(r"F\A.txt"), "A").unwrap();
        let (store, _) = store_with(&[key(&at(r"F\A.txt")), key(&at(r"F\a.txt"))]);
        rename_local(batch, &at("F"), "G", &store);
        let want = sorted(vec![key(&at(r"F\a.txt")), key(&at(r"G\A.txt"))]);
        assert_eq!(sorted(store.assigned_keys()), want, "batch={batch}");
    }
}

/// On a server that does not report where a rename landed, the gone file is noted all the same. When the
/// server cannot tell whether a file is there, its tag goes along as before. Fails when: the results of
/// such a rename do not carry the gone files, or an error is taken for "gone".
#[test]
fn a_rename_on_a_server_leaves_only_what_is_certainly_gone() {
    let url = |rel: &str| VirtualPath::from_string(&format!("sftp://host{rel}")).to_canonical_url();
    for batch in [false, true] {
        let (store, _) = store_with(&[url("/home/F/unknown.txt"), url("/home/F/gone.txt")]);
        let server = MockFileSystem::new(vec![]).presence_unknown(vec!["/home/F/unknown.txt"]);
        let server: Arc<dyn FileSystem> = Arc::new(server);
        let items = [(PathBuf::from("/home/F"), url("/home/F"), "G")];
        let free = AtomicBool::new(false);
        let (result, info) = rename(batch, &items, &server, &store, &free, &|| false);
        result.expect("rename");
        let want = sorted(vec![url("/home/F/gone.txt"), url("/home/G/unknown.txt")]);
        assert_eq!(sorted(store.assigned_keys()), want, "batch={batch}");
        let info = info.expect("the gone file is noted");
        assert_eq!(info.gone_sources.len(), 1, "batch={batch}");
        // A single rename does not invent the destination (#2353).
        assert_eq!(info.items.len(), usize::from(batch));
    }
}

/// A job canceled while it asks renames nothing: what it did not ask about would count as present.
/// Fails when: the rename runs all the same.
#[test]
fn a_rename_canceled_while_asking_renames_nothing() {
    for batch in [false, true] {
        let folder = PathBuf::from(r"C:\d\F");
        let gone = key(&folder.join("gone.txt"));
        let (store, _) = store_with(std::slice::from_ref(&gone));
        let mock = Arc::new(MockFileSystem::new(vec![]));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let items = [(folder.clone(), key(&folder), "G")];
        let canceled = AtomicBool::new(true);
        let (result, info) = rename(batch, &items, &fs, &store, &canceled, &|| false);
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "batch={batch}: {result:?}"
        );
        assert!(info.is_none());
        let calls = mock.get_calls();
        assert!(!calls.iter().any(|c| matches!(c, CallLog::Rename(..))));
        assert_eq!(store.assigned_keys(), [gone]);
    }
}
