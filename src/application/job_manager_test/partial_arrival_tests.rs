//! The tags of a folder that arrived only in part (#3444, #3449).
//!
//! A streaming transfer that skips one file reports the folder as `CopiedPartial`. It must stay out
//! of every record that can be undone, and yet the files that did arrive must get the tags of their
//! sources. The job and tag following are run together here, because the fault was between the two:
//! each was right about its own part, and the landing was dropped on the way.

use super::super::{
    CopyJob, FileJob, JobContext, MoveJob, SourceProbe, TransferSource, TransferUndoInfo,
};
use crate::application::tag_follow::{TagFollowPlan, TagSourceKeys, apply_all};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo};
use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::domain::tag::{TagColor, TagId};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::MockFileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Skips `skip.txt` in either case, and keeps the others beside the existing ones.
struct SkipOne;

impl JobUiDelegate for SkipOne {
    fn ask_overwrite(&self, conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        if conflict.name.eq_ignore_ascii_case("skip.txt") {
            OverwriteChoice::Skip
        } else {
            OverwriteChoice::KeepBoth
        }
    }
}

/// The folder `root` with the files `names` and the subfolder `sub` with `deep.txt`.
fn source(root: &Path, names: &[&str]) -> Arc<MockFileSystem> {
    let mut fs = MockFileSystem::new(vec![]);
    let row = |name: &str, at: PathBuf, kind| FileItem::new(name.to_string(), at, kind, 1, None, 0);
    let sub = root.join("sub");
    // What a tag can be on; the job asks whether it is there (#3466).
    fs.existing_paths = names.iter().map(|name| root.join(name)).collect();
    fs.existing_paths
        .extend([sub.clone(), sub.join("deep.txt")]);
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
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    store: &TagManager,
) -> (TransferUndoInfo, usize) {
    transfer_until(None, is_move, from, to, src_fs, dest_fs, store)
}

/// [`transfer`], canceled while the file `cancel_in` is being written.
fn transfer_until(
    cancel_in: Option<&str>,
    is_move: bool,
    from: &End,
    to: &End,
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    store: &TagManager,
) -> (TransferUndoInfo, usize) {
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
    run(is_move, items, to, dest_fs, keys, cancel_in, store)
}

/// Runs the job of `items` and applies the tags. The results are those of [`transfer`].
fn run(
    is_move: bool,
    items: Vec<TransferSource>,
    to: &End,
    dest_fs: Arc<dyn FileSystem>,
    keys: TagSourceKeys,
    cancel_in: Option<&str>,
    store: &TagManager,
) -> (TransferUndoInfo, usize) {
    run_with(
        is_move,
        items,
        to,
        dest_fs,
        keys,
        (cancel_in, None, None),
        store,
    )
}

/// What [`run_with`] does besides the job: the file to cancel in, the answer for every collision, and
/// a hook that sees the progress.
type Extras<'a> = (
    Option<&'a str>,
    Option<crate::domain::job_ui::UnattendedPolicy>,
    Option<&'a (dyn Fn(&ProgressInfo) + Sync)>,
);

/// [`run`] with [`Extras`].
fn run_with(
    is_move: bool,
    items: Vec<TransferSource>,
    to: &End,
    dest_fs: Arc<dyn FileSystem>,
    keys: TagSourceKeys,
    (cancel_in, unattended, hook): Extras,
    store: &TagManager,
) -> (TransferUndoInfo, usize) {
    let plan =
        TagFollowPlan::from_transfer_sources(is_move, &items, to.at.clone(), dest_fs.clone(), keys);
    let dest = to.path.clone();
    let job: Box<dyn FileJob> = if is_move {
        Box::new(MoveJob {
            probe_sources: Vec::new(),
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended,
            timestamp_tolerance: Default::default(),
            items,
            dest,
            dest_fs,
            hwnd: None,
        })
    } else {
        Box::new(CopyJob {
            probe_sources: plan.source_probes(store),
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended,
            timestamp_tolerance: Default::default(),
            items,
            dest,
            dest_fs,
            hwnd: None,
        })
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = |p: ProgressInfo| {
        if let Some(hook) = hook {
            hook(&p);
        }
        if p.processed_bytes > 0 && cancel_in == Some(p.current_item_name.as_str()) {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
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
        assert!(!info.partly_arrived[0].paired);
        assert_eq!(store.assigned_ids(&to.key(&["F", "new.txt"])), red);
        assert_eq!(store.assigned_ids(&keys[0]), red, "is_move={is_move}");
    }
}

/// `F` is created at a destination that does not tell names apart by case, and has two pairs that differ
/// only in case: one of `skip.txt` / `SKIP.txt` is skipped, and one of `a.txt` / `A.txt` is kept under
/// another name. Whichever file has the tag, it goes to where that file is and nowhere else. Fails when:
/// the new name is not noted, the other file of the pair is taken for the renamed one, or a folder that
/// arrived whole gets a list that is not complete.
#[test]
fn names_that_meet_in_a_partly_created_folder_keep_their_own_tags() {
    use crate::domain::file_system::NameEquivalence;
    let mut moved_tag = [false, false];
    for is_move in [false, true] {
        for tagged in ["a.txt", "A.txt", "skip.txt", "SKIP.txt", "new.txt"] {
            let dir = tempfile::tempdir().unwrap();
            let (from, to) = (
                End::sftp("/home/s"),
                End::local(dir.path().to_str().unwrap()),
            );
            let names = ["skip.txt", "SKIP.txt", "a.txt", "A.txt", "new.txt"];
            let src = source(&from.path.join("F"), &names);
            src.set_name_equivalence(NameEquivalence::Exact);
            let (store, red) = store_with(&[from.key(&["F", tagged])]);
            let disk = Arc::new(LocalFileSystem::new());
            let (info, _) = transfer(is_move, &from, &to, src, disk, &store);

            let label = format!("is_move={is_move} {tagged}");
            let partial = &info.partly_arrived[0];
            assert!(!partial.merged && !partial.paired, "{label}");
            let [renamed] = partial.descendants.as_slice() else {
                panic!("{label}: {:?}", partial.descendants);
            };
            let is_renamed = renamed.src == from.path.join("F").join(tagged);
            moved_tag[usize::from(is_renamed)] = true;
            let name = if is_renamed {
                renamed.dest.file_name().unwrap().to_str().unwrap()
            } else {
                tagged
            };
            let is_skipped = info
                .unarrived
                .iter()
                .any(|u| u.path == from.path.join("F").join(tagged));
            let mut want = vec![from.key(&["F", tagged])];
            if !is_skipped {
                want.push(to.key(&["F", name]));
                assert_eq!(store.assigned_ids(&want[1]), red, "{label}");
            }
            want.sort();
            let mut keys = store.assigned_keys();
            keys.sort();
            assert_eq!(keys, want, "{label}");
        }
    }
    assert_eq!(moved_tag, [true, true], "both kinds of file must be seen");

    // With nothing skipped, the results of the whole item keep their form.
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (
        End::sftp("/home/s"),
        End::local(dir.path().to_str().unwrap()),
    );
    let src = source(&from.path.join("F"), &["a.txt", "A.txt"]);
    src.set_name_equivalence(NameEquivalence::Exact);
    let (store, _) = store_with(&[]);
    let disk = Arc::new(LocalFileSystem::new());
    let (info, _) = transfer(false, &from, &to, src, disk, &store);
    assert_eq!(std::fs::read_dir(dir.path().join("F")).unwrap().count(), 3);
    assert_eq!(info.items.len(), 1);
    assert!(info.partly_arrived.is_empty() && info.descendant_items.is_empty());
}

/// #3475: one job reports both a skipped file and one gone from the source, for a folder created anew that
/// arrived only in part. The gone one has no row, and the others are not taken for gone. Fails when: the
/// probe is not noted for such a folder, or the skipped file is missing from the rows.
#[test]
fn a_partly_created_folder_notes_a_gone_source_beside_the_skipped_one() {
    use crate::domain::file_system::NameEquivalence;
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (
        End::sftp("/home/s"),
        End::local(dir.path().to_str().unwrap()),
    );
    let root = from.path.join("F");
    let src = source(&root, &["skip.txt", "SKIP.txt", "a.txt"]);
    src.set_name_equivalence(NameEquivalence::Exact);
    let tagged = ["skip.txt", "SKIP.txt", "a.txt", "gone.txt"];
    let (store, _) = store_with(&tagged.map(|name| from.key(&["F", name])));
    let disk = Arc::new(LocalFileSystem::new());
    let (info, _) = transfer(false, &from, &to, src, disk, &store);

    let [partial] = info.partly_arrived.as_slice() else {
        panic!("the folder arrived in part: {:?}", info.partly_arrived);
    };
    assert!(!partial.merged && !partial.paired);
    let [gone] = info.gone_sources.as_slice() else {
        panic!("one source is gone: {:?}", info.gone_sources);
    };
    assert_eq!(gone.item.path, root.join("gone.txt"));
    assert!(gone.is_missing_in(&partial.dest));
    let [skipped] = info.unarrived.as_slice() else {
        panic!("one file was skipped: {:?}", info.unarrived);
    };
    assert!(skipped.path == root.join("skip.txt") || skipped.path == root.join("SKIP.txt"));
}

/// `F` is created anew at a destination that does not tell names apart by case, and holds two files
/// and two subfolders that differ only in case. All of it arrives, and the ones that landed under
/// another name are noted in `renamed_below` (and not in `descendant_items`, which is for an ID-based
/// end). Fails when: a complete arrival drops the renamed children, they go to another list, or a
/// pair that kept its name is noted as renamed.
#[test]
fn names_that_meet_in_a_created_folder_are_noted_as_renamed_pairs() {
    for is_move in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (
            End::sftp("/home/s"),
            End::local(dir.path().to_str().unwrap()),
        );
        let root = from.path.join("F");
        let src = meeting_source(&root);
        let (store, _) = store_with(&[]);
        let disk = Arc::new(LocalFileSystem::new());
        let (info, _) = transfer(is_move, &from, &to, src, disk, &store);

        let label = format!("is_move={is_move}");
        assert_eq!(info.items.len(), 1, "{label}");
        assert!(info.partly_arrived.is_empty(), "{label}");
        assert!(info.descendant_items.is_empty(), "{label}");
        assert!(info.exact_sent_dirs.contains(&root), "{label}");
        let renamed = &info.renamed_below[&root];
        assert!(!renamed.is_empty(), "{label}");
        for child in renamed {
            assert!(child.dest.exists(), "{label}: {:?}", child.dest);
            // The names from `F` down differ: its own, or one of the folders above it.
            let tail = |path: &Path| -> Vec<String> {
                let names: Vec<_> = path
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect();
                names[names.len() - (child.rel_dir.len() + 1)..].to_vec()
            };
            assert_ne!(tail(&child.src), tail(&child.dest), "{label}: {child:?}");
        }
        // One of each pair kept its name, so one file and one folder (or what is below it) are noted.
        let srcs: Vec<_> = renamed.iter().map(|c| c.src.clone()).collect();
        let is_file = |c: &&super::super::DescendantLanding| {
            c.src.extension().is_some_and(|e| e == "txt") && c.rel_dir.len() == 1
        };
        assert_eq!(
            renamed.iter().filter(is_file).count(),
            1,
            "{label}: {srcs:?}"
        );
        // Of the folder that went into the other one, both it and what is below it (#3475).
        let is_noted = |dir: &str, file: &str| {
            let dir = root.join(dir);
            srcs.contains(&dir.join(file)) && srcs.contains(&dir)
        };
        assert!(
            is_noted("sub", "deep.txt") || is_noted("Sub", "up.txt"),
            "{label}: {srcs:?}"
        );
        assert_eq!(renamed.len(), 3, "{label}: {srcs:?}");
    }
}

/// `F` at `root` on a server that tells names apart by case: the files `a.txt` and `A.txt`, and the
/// folders `sub` (with `deep.txt`) and `Sub` (with `up.txt`).
fn meeting_source(root: &Path) -> Arc<MockFileSystem> {
    let mut src = source(root, &["a.txt", "A.txt"]);
    let row = |name: &str, at: PathBuf, kind| FileItem::new(name.to_string(), at, kind, 1, None, 0);
    let upper = root.join("Sub");
    src.mark_as_dir(upper.clone());
    let upper_file = upper.join("up.txt");
    let known = &mut Arc::get_mut(&mut src)
        .expect("not shared yet")
        .existing_paths;
    known.extend([upper.clone(), upper_file.clone()]);
    src.set_read_data(upper_file.clone(), b"up".to_vec());
    src.set_directory_listing(
        upper.clone(),
        vec![row("up.txt", upper_file, FileType::File)],
    );
    let mut rows = vec![
        row("sub", root.join("sub"), FileType::Directory),
        row("Sub", upper, FileType::Directory),
    ];
    for name in ["a.txt", "A.txt"] {
        rows.push(row(name, root.join(name), FileType::File));
    }
    src.set_directory_listing(root.to_path_buf(), rows);
    src.set_name_equivalence(crate::domain::file_system::NameEquivalence::Exact);
    src
}

/// The same `F` as [`names_that_meet_in_a_created_folder_are_noted_as_renamed_pairs`], with a tag on one
/// of its files at a time. The tag goes to where that file arrived, also under another name or below a
/// renamed folder, and nowhere else; a move leaves none at the source. Fails when: the renamed file is
/// tagged under its old name (the tag lands on the other file of the pair, #3451), or the file that kept
/// its name takes the pair of the renamed one.
#[test]
fn names_that_meet_in_a_created_folder_keep_their_own_tags() {
    let mut seen = [false, false];
    for is_move in [false, true] {
        for tagged in [
            &["a.txt"][..],
            &["A.txt"],
            &["sub", "deep.txt"],
            &["Sub", "up.txt"],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (from, to) = (
                End::sftp("/home/s"),
                End::local(dir.path().to_str().unwrap()),
            );
            let root = from.path.join("F");
            let src = meeting_source(&root);
            let mut key = vec!["F"];
            key.extend_from_slice(tagged);
            let (store, red) = store_with(&[from.key(&key)]);
            let disk = Arc::new(LocalFileSystem::new());
            let (info, _) = transfer(is_move, &from, &to, src, disk, &store);

            let label = format!("is_move={is_move} {tagged:?}");
            let sent = tagged.iter().fold(root.clone(), |at, name| at.join(name));
            // Where the file is: its pair, else its own names.
            let landed: Vec<String> = match info.renamed_below[&root].iter().find(|c| c.src == sent)
            {
                Some(child) => {
                    seen[1] = true;
                    let names: Vec<String> = child
                        .dest
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    names[names.len() - (child.rel_dir.len() + 1)..].to_vec()
                }
                None => {
                    seen[0] = true;
                    key.iter().map(|n| n.to_string()).collect()
                }
            };
            let landed: Vec<&str> = landed.iter().map(String::as_str).collect();
            assert!(
                dir.path().join(landed.join("\\")).exists(),
                "{label}: {landed:?}"
            );
            let mut want = vec![to.key(&landed)];
            assert_eq!(store.assigned_ids(&want[0]), red, "{label}");
            if !is_move {
                want.push(from.key(&key));
            }
            assert_tagged(&store, want, &label);
        }
    }
    assert_eq!(seen, [true, true], "both kinds of file must be seen");
}

/// Asserts that exactly `want` have tags.
fn assert_tagged(store: &TagManager, mut want: Vec<String>, label: &str) {
    let mut keys = store.assigned_keys();
    keys.sort();
    want.sort();
    assert_eq!(keys, want, "{label}");
}

/// The transfer stops in the middle of one file of `F`, by a dropped connection or by the user. The
/// files that were written before it get the tags of their sources; the one being written and those not
/// tried get none, and neither do the files of the user in an existing `F`. The source keeps its tags,
/// for a move too, and nothing goes into the record. Fails when: what arrived is dropped, the files
/// that a cancellation left behind are taken for arrived, or the tags follow by name alone.
#[test]
fn a_folder_that_stopped_midway_gets_the_tags_of_what_arrived() {
    // The queue takes the last one first, and `sub` at the end.
    let names = ["left.txt", "broken.txt", "both.txt", "new.txt"];
    let all = [
        &["F"][..],
        &["F", "left.txt"],
        &["F", "broken.txt"],
        &["F", "both.txt"],
        &["F", "new.txt"],
        &["F", "gone.txt"],
        &["F", "sub"],
        &["F", "sub", "deep.txt"],
    ];
    for (from, to) in [
        (End::local("C:\\src"), End::sftp("/home/d")),
        (End::sftp("/home/s"), End::local("C:\\dest")),
    ] {
        for (is_move, merged, is_cancel, is_deep) in (0..16).map(|bits| {
            let bit = |at: u32| bits & (1 << at) != 0;
            (bit(0), bit(1), bit(2), bit(3))
        }) {
            let label = format!(
                "to={:?} move={is_move} merged={merged} cancel={is_cancel} deep={is_deep}",
                to.at
            );
            let there = to.path.join("F");
            let existing = ["F", "F/left.txt", "F/both.txt", "F/gone.txt"]
                .map(|name| to.path.join(name).to_str().unwrap().to_string());
            let dest = match merged {
                true => MockFileSystem::new(existing.iter().map(String::as_str).collect()),
                false => MockFileSystem::new(vec![]),
            };
            dest.mark_as_dir(there);
            let src = source(&from.path.join("F"), &names);
            let stop = if is_deep { "deep.txt" } else { "broken.txt" };
            if !is_cancel {
                let dir = from.path.join(if is_deep { "F/sub" } else { "F" });
                src.set_read_breaks(dir.join(stop));
            }
            // A file that is gone from the source stays tagged there. In a new folder its tag goes
            // along by name, as for a folder that arrived whole.
            let tagged: Vec<_> = all
                .iter()
                .filter(|names| merged || names.last() != Some(&"gone.txt"))
                .collect();
            let keys: Vec<String> = tagged.iter().map(|names| from.key(names)).collect();
            let (store, _) = store_with(&keys);
            let cancel_in = is_cancel.then_some(stop);
            let (info, recorded) =
                transfer_until(cancel_in, is_move, &from, &to, src, Arc::new(dest), &store);

            assert!(info.items.is_empty() && recorded == 0, "{label}");
            assert!(info.changed_any, "{label}");
            let partial = &info.partly_arrived[0];
            assert_eq!(
                (partial.merged, partial.paired),
                (merged, merged),
                "{label}"
            );
            let mut want = keys;
            want.extend([to.key(&["F"]), to.key(&["F", "new.txt"])]);
            // A file that meets one of the user's lands beside it.
            let landed = |name: &str| {
                let pair = partial.descendants.iter().find(|c| c.src.ends_with(name));
                let at = pair.map(|c| c.dest.file_name().unwrap().to_str().unwrap().to_string());
                assert!(!merged || at.as_deref() != Some(name), "{label} {name}");
                to.key(&["F", at.as_deref().unwrap_or(name)])
            };
            want.push(landed("both.txt"));
            if is_deep {
                want.extend([
                    landed("left.txt"),
                    to.key(&["F", "broken.txt"]),
                    to.key(&["F", "sub"]),
                ]);
            }
            assert_tagged(&store, want, &label);
        }
    }
}

/// The connection is gone when a folder is to be created. The streaming copy goes on, because the
/// folder could be there already, and stops at the first file in it. A folder that is not there gets no
/// tag. Fails when: the creation failure is not noted, or a folder in which a file arrived counts as
/// missing.
#[test]
fn a_folder_that_could_not_be_created_gets_no_tag() {
    use crate::domain::error::AppError;
    let (from, to) = (End::local("C:\\src"), End::sftp("/home/d"));
    let root = from.path.join("F");
    for (is_cancel, failing, stop, arrived) in [
        (
            false,
            "F/sub",
            "F/sub/deep.txt",
            vec![vec!["F"], vec!["F", "new.txt"]],
        ),
        (
            true,
            "F/sub",
            "F/sub/deep.txt",
            vec![vec!["F"], vec!["F", "new.txt"]],
        ),
        (false, "F", "F/new.txt", vec![]),
        // The server says so for a folder that exists.
        (
            false,
            "F",
            "F/sub/deep.txt",
            vec![vec!["F"], vec!["F", "new.txt"], vec!["F", "sub"]],
        ),
    ] {
        let label = format!("cancel={is_cancel} {failing} {stop}");
        let src = source(&root, &["new.txt"]);
        let name = stop.rsplit('/').next().unwrap();
        if !is_cancel {
            src.set_read_breaks(from.path.join(stop));
        }
        let dest = MockFileSystem::new(vec![]);
        let failure: fn() -> AppError = || AppError::Io(std::io::ErrorKind::ConnectionReset.into());
        let at = PathBuf::from(format!("/home/d/{failing}"));
        dest.create_dir_errors.lock().unwrap().insert(at, failure);
        let mut want = vec![
            from.key(&["F"]),
            from.key(&["F", "new.txt"]),
            from.key(&["F", "sub"]),
            from.key(&["F", "sub", "deep.txt"]),
        ];
        let (store, _) = store_with(&want);
        let cancel_in = is_cancel.then_some(name);
        transfer_until(cancel_in, false, &from, &to, src, Arc::new(dest), &store);
        want.extend(arrived.iter().map(|names| to.key(names)));
        assert_tagged(&store, want, &label);
    }
}

/// From Google Drive, a subfolder that cannot be listed. Its pair is noted when it is created, but it
/// did not arrive as a whole, so it gets no tag until it is tried again. Fails when: the pair of the
/// item that failed is handed over.
#[test]
fn a_subfolder_from_an_id_based_source_that_cannot_be_listed_gets_no_tag() {
    let src = MockFileSystem::new(vec![]).with_flat_id_children("gdrive://none", vec![]);
    let at = |id: &str| PathBuf::from(format!("gdrive://{id}"));
    let row = |name: &str, id, kind| FileItem::new(name.to_string(), at(id), kind, 1, None, 0);
    for (id, name) in [("top", "F"), ("sub", "sub")] {
        src.mark_as_dir(at(id));
        src.set_item_name(at(id), name);
    }
    src.set_item_name(at("file"), "a.txt");
    src.set_read_data(at("file"), b"a".to_vec());
    let rows = vec![
        row("sub", "sub", FileType::Directory),
        row("a.txt", "file", FileType::File),
    ];
    src.set_directory_listing(at("top"), rows);
    src.set_error(at("sub"), "gone".to_string());

    let src: Arc<dyn FileSystem> = Arc::new(src);
    let key = |id: &str| VirtualPath::from_string(&format!("gdrive://{id}")).to_canonical_url();
    let mut want = vec![key("top"), key("sub"), key("file")];
    let (store, _) = store_with(&want);
    let items = vec![TransferSource {
        dest_name: None,
        descend: None,
        subtree: None,
        path: at("top"),
        name: "F".to_string(),
        fs: src.clone(),
        rel_dir: Vec::new(),
    }];
    let mut keys = TagSourceKeys::default();
    keys.insert(&src, at("top"), key("top"));
    let to = End::sftp("/home/d");
    run(
        false,
        items,
        &to,
        Arc::new(MockFileSystem::new(vec![])),
        keys,
        None,
        &store,
    );
    want.extend([to.key(&["F"]), to.key(&["F", "a.txt"])]);
    assert_tagged(&store, want, "");
}

/// Writing into an archive is settled at the end. If that fails, nothing arrived, also of a folder that
/// had stopped midway. Fails when: what arrived is kept for an item that is put back to failed.
#[test]
fn a_failed_commit_leaves_no_tags() {
    let (from, to) = (End::sftp("/home/s"), End::local("C:\\dest"));
    let src = source(&from.path.join("F"), &["broken.txt", "new.txt"]);
    src.set_read_breaks(from.path.join("F/broken.txt"));
    let dest = MockFileSystem::new(vec![]);
    *dest.commit_batch_fail.lock().unwrap() = true;
    let keys = vec![from.key(&["F"]), from.key(&["F", "new.txt"])];
    let (store, _) = store_with(&keys);
    let (info, _) = transfer(false, &from, &to, src, Arc::new(dest), &store);
    assert!(info.partly_arrived.is_empty() && !info.changed_any);
    assert_tagged(&store, keys, "");
}

/// From a server that tells names apart by case, `F` holds the folders `Sub` (with a file) and `sub`
/// (empty), and the copy stops at a later file. On the disk `sub` meets `Sub`, so creating it fails, and
/// the tag of `sub` goes where it landed, as when nothing failed. Fails when: the folder that `sub` met
/// is taken for one that could not be created.
#[test]
fn a_folder_that_meets_another_of_the_transfer_keeps_its_tag_when_the_copy_stops() {
    use crate::domain::file_system::NameEquivalence;
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (
        End::sftp("/home/s"),
        End::local(dir.path().to_str().unwrap()),
    );
    let root = from.path.join("F");
    let src = source(&root, &["broken.txt"]);
    src.set_name_equivalence(NameEquivalence::Exact);
    src.set_read_breaks(root.join("broken.txt"));
    let row = |name: &str, kind| FileItem::new(name.to_string(), root.join(name), kind, 1, None, 0);
    for name in ["Sub", "sub"] {
        src.mark_as_dir(root.join(name));
    }
    src.set_directory_listing(
        root.clone(),
        vec![
            row("broken.txt", FileType::File),
            row("sub", FileType::Directory),
            row("Sub", FileType::Directory),
        ],
    );
    let file = root.join("Sub").join("x.txt");
    src.set_read_data(file.clone(), b"x".to_vec());
    src.set_directory_listing(
        root.join("Sub"),
        vec![FileItem::new(
            "x.txt".to_string(),
            file,
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_directory_listing(root.join("sub"), vec![]);
    let (store, red) = store_with(&[from.key(&["F", "sub"])]);
    transfer(
        false,
        &from,
        &to,
        src,
        Arc::new(LocalFileSystem::new()),
        &store,
    );
    assert_eq!(store.assigned_ids(&to.key(&["F", "Sub"])), red);
}

/// `F` from a server that tells names apart by case, with the empty folders `Sub` and `sub`, into a
/// destination that does not, where neither can be created. The copy stops at a later file. Neither
/// folder is there, so neither tag goes to it. Fails when: only the first of two folders that share a
/// destination is taken for one that could not be created.
#[test]
fn two_folders_that_could_not_be_created_at_one_place_get_no_tag() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::NameEquivalence;
    let (from, to) = (End::local("C:\\src"), End::sftp("/home/d"));
    let root = from.path.join("F");
    let src = source(&root, &["broken.txt"]);
    src.set_name_equivalence(NameEquivalence::Exact);
    src.set_read_breaks(root.join("broken.txt"));
    let row = |name: &str, kind| FileItem::new(name.to_string(), root.join(name), kind, 1, None, 0);
    for name in ["Sub", "sub"] {
        src.mark_as_dir(root.join(name));
        src.set_directory_listing(root.join(name), vec![]);
    }
    src.set_directory_listing(
        root.clone(),
        vec![
            row("broken.txt", FileType::File),
            row("sub", FileType::Directory),
            row("Sub", FileType::Directory),
        ],
    );
    let dest = || {
        let dest = MockFileSystem::new(vec![]);
        dest.set_name_equivalence(NameEquivalence::IgnoreCase);
        for name in ["F/Sub", "F/sub"] {
            let failure: fn() -> AppError =
                || AppError::Io(std::io::ErrorKind::PermissionDenied.into());
            let at = PathBuf::from(format!("/home/d/{name}"));
            dest.create_dir_errors.lock().unwrap().insert(at, failure);
        }
        Arc::new(dest)
    };
    for tagged in ["Sub", "sub"] {
        let want = vec![from.key(&["F", tagged])];
        let (store, _) = store_with(&want);
        transfer(false, &from, &to, src.clone(), dest(), &store);
        assert_tagged(&store, want, tagged);
    }
}

/// With "Keep the newer one", `a.txt` arrives and the newer `A.txt` of a server that tells names apart
/// by case is to replace it on a destination that does not. Its source cannot be opened, or the
/// destination file cannot, because another program holds it. The destination still holds `a.txt`, so
/// it keeps its tag. Fails when: the landing of the earlier file is dropped before the replacement
/// truncates it.
#[test]
fn a_replacement_that_fails_before_writing_keeps_the_earlier_landing() {
    use crate::domain::file_system::NameEquivalence;
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;
    for is_locked in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (
            End::sftp("/home/s"),
            End::local(dir.path().to_str().unwrap()),
        );
        let root = from.path.join("F");
        // The queue takes `a.txt` first.
        let src = source(&root, &["A.txt", "a.txt"]);
        src.set_name_equivalence(NameEquivalence::Exact);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let new = old + std::time::Duration::from_secs(60);
        let mut times = src.item_modified.lock().unwrap();
        times.insert(root.join("a.txt"), old);
        times.insert(root.join("A.txt"), new);
        drop(times);
        if !is_locked {
            src.set_open_read_unsupported(root.join("A.txt"));
        }
        let landed = dir.path().join("F").join("a.txt");
        // Opened without sharing once `a.txt` is written.
        let holder = std::sync::Mutex::new(None);
        let hold = |p: &ProgressInfo| {
            let mut holder = holder.lock().unwrap();
            if is_locked && p.processed_items == 1 && holder.is_none() {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&landed);
                *holder = Some(file.expect("the written file"));
            }
        };
        let want = vec![from.key(&["F", "a.txt"])];
        let (store, _) = store_with(&want);
        let src_fs: Arc<dyn FileSystem> = src;
        let items = vec![TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: root.clone(),
            name: "F".to_string(),
            fs: src_fs.clone(),
            rel_dir: Vec::new(),
        }];
        let mut keys = TagSourceKeys::default();
        keys.insert(&src_fs, root, from.key(&["F"]));
        let disk = Arc::new(LocalFileSystem::new());
        let extras = (None, Some(UnattendedPolicy::KeepNewer), Some(&hold as _));
        let (info, _) = run_with(false, items, &to, disk, keys, extras, &store);
        let label = format!("locked={is_locked}");
        assert_eq!(info.partly_arrived.len(), 1, "{label} {info:?}");
        assert_eq!(holder.lock().unwrap().is_some(), is_locked, "{label}");
        drop(holder);
        assert_eq!(
            std::fs::read_to_string(&landed).unwrap(),
            "a.txt",
            "{label}"
        );
        let mut want = want;
        want.push(to.key(&["F", "a.txt"]));
        assert_tagged(&store, want, &label);
    }
}

/// Google Drive can hold two folders named `Sub` side by side. Both are carried into one new folder, the
/// second merges into the first, which was created, and the copy stops at a later file. The second
/// folder's tag goes to `Sub`, as when nothing failed. Fails when: the second one is taken for a folder
/// that could not be created, because its place is the one it was given.
#[test]
fn a_folder_that_shares_the_name_of_a_created_one_keeps_its_tag() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = (
        End::sftp("/home/s"),
        End::local(dir.path().to_str().unwrap()),
    );
    let root = from.path.join("F");
    let mut src = source(&root, &["broken.txt"]);
    let known = &mut Arc::get_mut(&mut src)
        .expect("not shared yet")
        .existing_paths;
    known.extend(["id1", "id2"].map(|id| root.join(id)));
    src.set_read_breaks(root.join("broken.txt"));
    let row = |id: &str, kind| FileItem::new("Sub".to_string(), root.join(id), kind, 1, None, 0);
    let mut rows = vec![FileItem::new(
        "broken.txt".to_string(),
        root.join("broken.txt"),
        FileType::File,
        1,
        None,
        0,
    )];
    for id in ["id2", "id1"] {
        src.mark_as_dir(root.join(id));
        src.set_item_name(root.join(id), "Sub");
        src.set_directory_listing(root.join(id), vec![]);
        rows.push(row(id, FileType::Directory));
    }
    src.set_directory_listing(root.clone(), rows);
    for tagged in ["id1", "id2"] {
        let want = vec![from.key(&["F", tagged])];
        let (store, red) = store_with(&want);
        transfer(
            false,
            &from,
            &to,
            src.clone(),
            Arc::new(LocalFileSystem::new()),
            &store,
        );
        assert_eq!(store.assigned_ids(&to.key(&["F", "Sub"])), red, "{tagged}");
        std::fs::remove_dir_all(dir.path().join("F")).unwrap();
    }
}

/// A probe of `path` owned by the item `item`.
fn of_item(item: &Path, path: PathBuf) -> SourceProbe {
    SourceProbe {
        item: item.to_path_buf(),
        path,
    }
}

/// Copies the folder `src_root/F` to `dest` with `probe_sources` and returns the results.
fn probing_copy(src_root: &Path, dest: &Path, probes: Vec<SourceProbe>) -> TransferUndoInfo {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let disk: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let folder = src_root.join("F");
    let job = CopyJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: TransferSource::all_from(vec![folder], vec!["F".to_string()], &disk),
        probe_sources: probes,
        dest: dest.to_path_buf(),
        dest_fs: disk,
        hwnd: None,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &SkipOne,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).expect("the copy succeeds");
    ctx.transfer_undo.borrow().clone().expect("the results")
}

/// Probed sources that were absent before the transfer are noted in `gone_sources`, and only those.
/// Fails when: an existing probed source is noted, a missing one is not, or the copy itself changes.
#[test]
fn copy_job_notes_probed_sources_that_are_gone() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let f = src.path().join("F");
    std::fs::create_dir(&f).unwrap();
    std::fs::write(f.join("a.txt"), b"a").unwrap();
    std::fs::write(f.join("b.txt"), b"b").unwrap();
    let probes = ["a.txt", "b.txt", "gone.txt"]
        .map(|n| of_item(&f, f.join(n)))
        .to_vec();
    let info = probing_copy(src.path(), dst.path(), probes);
    let gone: Vec<PathBuf> = info
        .gone_sources
        .iter()
        .map(|g| g.item.path.clone())
        .collect();
    assert_eq!(gone, vec![f.join("gone.txt")]);
    assert!(dst.path().join("F").join("a.txt").exists());
    assert!(dst.path().join("F").join("b.txt").exists());
    assert_eq!(info.items.len(), 1);
}

/// A probe under no item is not asked, and neither is the item itself.
/// Fails when: a path outside the items, or the item's own path, is noted.
#[test]
fn copy_job_ignores_probes_outside_its_items() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let f = src.path().join("F");
    std::fs::create_dir(&f).unwrap();
    std::fs::write(f.join("a.txt"), b"a").unwrap();
    let probes = vec![
        // Names an item that is not in the job.
        SourceProbe {
            item: src.path().join("other"),
            path: src.path().join("other").join("x.txt"),
        },
        SourceProbe {
            item: src.path().join("Fx"),
            path: src.path().join("Fx").join("y.txt"),
        },
        // The item itself.
        of_item(&f, f.clone()),
    ];
    let info = probing_copy(src.path(), dst.path(), probes);
    assert!(info.gone_sources.is_empty());
    let dst2 = tempfile::tempdir().unwrap();
    let none = probing_copy(src.path(), dst2.path(), Vec::new());
    assert!(none.gone_sources.is_empty());
}

/// In a really case-sensitive folder holding only `A.txt`, a probe of `a.txt` is gone, and the
/// path carries the exact-case flags for the folders above it.
/// Fails when: `a.txt` is taken as present because of `A.txt`, or the case rule is not noted.
#[test]
fn copy_job_notes_a_probed_source_that_differs_only_in_case() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let f = src.path().join("F");
    std::fs::create_dir(&f).unwrap();
    if !crate::infrastructure::local_filesystem::query::set_case_sensitive(&f, true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return;
    }
    std::fs::write(f.join("A.txt"), b"a").unwrap();
    let info = probing_copy(
        src.path(),
        dst.path(),
        vec![of_item(&f, f.join("a.txt")), of_item(&f, f.join("A.txt"))],
    );
    assert_eq!(info.gone_sources.len(), 1);
    let gone = &info.gone_sources[0].item;
    assert_eq!(gone.path, f.join("a.txt"));
    assert!(gone.exact_components.last().copied().unwrap_or(false));
}

/// Moves the folder `src_root/F` to `dest` with `probe_sources` and returns the results.
fn probing_move(src_root: &Path, dest: &Path, probes: Vec<SourceProbe>) -> TransferUndoInfo {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let disk: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: TransferSource::all_from(vec![src_root.join("F")], vec!["F".to_string()], &disk),
        probe_sources: probes,
        dest: dest.to_path_buf(),
        dest_fs: disk,
        hwnd: None,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &SkipOne,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).expect("the move succeeds");
    ctx.transfer_undo.borrow().clone().expect("the results")
}

/// A move asks before it carries anything (#3467): afterwards every source is gone. So is the folder,
/// whose rule about case has to be known by then. Fails when: the question comes after the move, a
/// present file is noted, or the rule is asked too late.
#[test]
fn move_job_notes_probed_sources_that_are_gone_before_it_carries_them() {
    let dir = tempfile::tempdir().unwrap();
    let (f, dest) = (dir.path().join("F"), dir.path().join("d"));
    std::fs::create_dir(&f).unwrap();
    std::fs::create_dir(&dest).unwrap();
    let exact = crate::infrastructure::local_filesystem::query::set_case_sensitive(&f, true);
    std::fs::write(f.join("A.txt"), b"a").unwrap();
    let probes = ["A.txt", "gone.txt"]
        .map(|n| of_item(&f, f.join(n)))
        .to_vec();
    let info = probing_move(dir.path(), &dest, probes);
    assert!(!f.exists() && dest.join("F").join("A.txt").exists());
    let [gone] = info.gone_sources.as_slice() else {
        panic!("one source is gone: {:?}", info.gone_sources);
    };
    assert_eq!(gone.item.path, f.join("gone.txt"));
    assert!(gone.arrived_in.is_empty());
    assert_eq!(gone.item.exact_components.last(), Some(&exact));
}

/// PR #3473 review: `back.txt` is restored before its folder `F` is moved whole, and the job is canceled
/// after that, with `H` still to come. The file is at the destination, so it is noted as arrived. Fails
/// when: a local destination is not asked after a cancellation.
#[test]
fn a_canceled_move_job_notes_a_restored_source_that_it_carried_before() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("d");
    assert_eq!(
        arrived_in_a_canceled_move(dir.path(), &dest, &[]),
        [true, false]
    );
}

/// PR #3473 review: the same move to a share, which is also served by `LocalFileSystem`, to a local folder
/// that is a link to the share, and to a recorded place below a local folder that is such a link. A lookup
/// on a stalled share would hold the cancellation, so nothing is noted as arrived. Fails when: a share
/// is asked after a cancellation, or only the destination is judged and not the place below it.
#[test]
fn a_canceled_move_job_does_not_ask_a_share() {
    for (link, dest, placed_in) in [
        (None, None, None),
        (Some("link"), Some("link"), None),
        (Some("base/archive"), Some("base"), Some("archive")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let Some(share) = super::merge_tag_tests::over_the_share(dir.path()) else {
            return;
        };
        let share = share.join("d");
        std::fs::create_dir(dir.path().join("base")).unwrap();
        if let Some(link) = link
            && let Err(e) = std::os::windows::fs::symlink_dir(&share, dir.path().join(link))
        {
            eprintln!("skipped: a symbolic link cannot be created: {e}");
            return;
        }
        let dest = dest.map_or(share, |rel| dir.path().join(rel));
        let placed_in: Vec<String> = placed_in.into_iter().map(str::to_string).collect();
        assert_eq!(
            arrived_in_a_canceled_move(dir.path(), &dest, &placed_in),
            [false, false],
            "link: {link:?}"
        );
    }
}

/// Moves `G`, `F` and `H` of `root` to `placed_in` below `dest`, which is its folder `d`. `F\back.txt` is restored before
/// `F` is carried, and the job is canceled once `F` has left. Whether `back.txt` and `gone.txt` are
/// noted as arrived.
fn arrived_in_a_canceled_move(root: &Path, dest: &Path, placed_in: &[String]) -> Vec<bool> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let at = |rel: &str| root.join(rel);
    std::fs::create_dir(at("d")).unwrap();
    let names = ["G", "F", "H"];
    for name in names {
        std::fs::create_dir(at(name)).unwrap();
        std::fs::write(at(name).join("x.txt"), "x").unwrap();
    }
    // An instance for each item, so that they are carried one after the other.
    let items = names
        .iter()
        .flat_map(|name| {
            let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
            TransferSource::all_from(vec![at(name)], vec![name.to_string()], &fs)
                .into_iter()
                .map(|source| source.with_rel_segments(placed_in.to_vec()))
        })
        .collect();
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        probe_sources: ["back.txt", "gone.txt"]
            .map(|n| of_item(&at("F"), at("F").join(n)))
            .to_vec(),
        dest: dest.to_path_buf(),
        dest_fs: Arc::new(LocalFileSystem::new()),
        hwnd: None,
    };
    let cancel = AtomicBool::new(false);
    let progress = |_: ProgressInfo| {
        if !at("F").exists() {
            cancel.store(true, Ordering::SeqCst);
        } else if at("d/G").exists() && !at("d/F").exists() {
            std::fs::write(at("F/back.txt"), "back").unwrap();
        }
    };
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &SkipOne,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let _ = job.execute(&ctx);
    assert!(cancel.load(Ordering::SeqCst), "canceled");
    assert!(at("d/F/back.txt").exists(), "restored and carried");
    let info = ctx.transfer_undo.borrow().clone().expect("the results");
    let paths: Vec<_> = info
        .gone_sources
        .iter()
        .map(|g| g.item.path.clone())
        .collect();
    assert_eq!(paths, ["back.txt", "gone.txt"].map(|n| at("F").join(n)));
    info.gone_sources
        .iter()
        .map(|g| !g.arrived_in.is_empty())
        .collect()
}
