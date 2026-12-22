//! The tags of a folder that merged into an existing one (#3446): they go to what arrived, under the
//! name it arrived with, and not to a file that was there before. The results come from real jobs.

use super::super::{
    CopyJob, DuplicateItem, DuplicateJob, FileJob, JobContext, MoveJob, TransferSource,
    TransferUndoInfo,
};
use crate::application::tag_follow::{TagFollowPlan, TagSourceKeys, apply_all};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ProgressInfo};
use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice, UnattendedPolicy};
use crate::domain::tag::{TagColor, TagId};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::MockFileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct KeepBoth;

impl JobUiDelegate for KeepBoth {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        OverwriteChoice::KeepBoth
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Copy,
    Move,
    VerifiedMove,
}

const MODES: [Mode; 3] = [Mode::Copy, Mode::Move, Mode::VerifiedMove];

/// A source: the folder, its file system and its tag key.
type Source = (PathBuf, Arc<dyn FileSystem>, String);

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

/// Carries `srcs` to `dest` and applies the tags that the results give.
fn transfer(
    mode: Mode,
    srcs: &[Source],
    (dest, dest_fs): (&Path, Arc<dyn FileSystem>),
    unattended: Option<UnattendedPolicy>,
    store: &TagManager,
) -> TransferUndoInfo {
    transfer_until(mode, srcs, (dest, dest_fs), unattended, store, &|| false)
}

/// [`transfer`], cancelled as soon as `stop` is true on a progress report.
fn transfer_until(
    mode: Mode,
    srcs: &[Source],
    (dest, dest_fs): (&Path, Arc<dyn FileSystem>),
    unattended: Option<UnattendedPolicy>,
    store: &TagManager,
    stop: &(dyn Fn() -> bool + Sync),
) -> TransferUndoInfo {
    // The shell needs COM, which the job manager starts on its worker thread.
    let _com = ComScope::new();
    let items: Vec<TransferSource> = srcs
        .iter()
        .map(|(path, fs, _)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: path.clone(),
            name: path.file_name().unwrap().to_str().unwrap().to_string(),
            fs: fs.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    let mut keys = TagSourceKeys::default();
    for (path, fs, key) in srcs {
        keys.insert(fs, path.clone(), key.clone());
    }
    let plan = TagFollowPlan::from_transfer_sources(
        mode != Mode::Copy,
        &items,
        VirtualPath::from_string(dest.to_str().unwrap()),
        dest_fs.clone(),
        keys,
    );
    let dest = dest.to_path_buf();
    let job: Box<dyn FileJob> = if mode == Mode::Copy {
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
    } else {
        Box::new(MoveJob {
            probe_sources: plan.source_probes(store),
            verify: mode == Mode::VerifiedMove,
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
    let cancel = AtomicBool::new(false);
    let progress = |_: ProgressInfo| {
        if stop() {
            cancel.store(true, Ordering::SeqCst);
        }
    };
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &KeepBoth,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let cancelled = cancel.load(Ordering::SeqCst);
    assert_eq!(result.is_ok(), !cancelled, "{mode:?}: {result:?}");
    let info = ctx.transfer_undo.borrow().clone().expect("the results");
    let (recorded, _) = plan.resolve_with_spans(store, !cancelled, Some(&info));
    let unrecorded = plan.unrecorded_changes(store, Some(&info));
    apply_all(store, &recorded);
    apply_all(store, &unrecorded);
    info
}

/// `path` over `\\localhost\C$\…`, which the shell treats as another volume. `None` where the
/// administrative share cannot be reached.
pub(super) fn over_the_share(path: &Path) -> Option<PathBuf> {
    let (drive, rest) = path.to_str()?.split_once(":\\")?;
    let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    if !share.is_dir() {
        eprintln!("skipped: the administrative share cannot be reached");
        return None;
    }
    Some(share)
}

/// The real shell merges `F` into an existing one. `gone.txt` and `box\gone.txt` have a tag but are no
/// longer at the source, and the destination has files of those names. `sub` is new there, so a move
/// within a volume carries it in one event that does not name `sub\deep.txt`; `box` merges into `BOX`,
/// and the existing `old` gets nothing at all. The same holds to another volume, and for a verified move,
/// which copies and then deletes. Fails when: a tag goes to a file that was there before, the content of
/// a folder carried in one piece is taken for not arrived, a merged subfolder is taken for one carried in
/// one piece, or a route drops the pairs.
#[test]
fn a_shell_merge_tags_only_what_arrived() {
    for mode in [Mode::Copy, Mode::Move, Mode::VerifiedMove] {
        for to_share in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let at = |rel: &str| dir.path().join(rel);
            let put = |rel: &str, text: &str| {
                std::fs::create_dir_all(at(rel).parent().unwrap()).unwrap();
                std::fs::write(at(rel), text).unwrap();
            };
            for rel in ["new.txt", r"sub\deep.txt", r"box\in.txt", r"old\x.txt"] {
                put(&format!(r"s\F\{rel}"), "sent");
            }
            // Newer, so that "Keep the newer one" leaves it.
            for rel in ["gone.txt", r"BOX\gone.txt", r"old\x.txt"] {
                put(&format!(r"d\F\{rel}"), "kept");
            }
            std::fs::File::options()
                .write(true)
                .open(at(r"s\F\old\x.txt"))
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86400))
                .unwrap();
            let dest = match to_share {
                false => at("d"),
                true => match over_the_share(&at("d")) {
                    Some(share) => share,
                    None => continue,
                },
            };

            let arrived = [
                ("new.txt", "new.txt"),
                (r"sub\deep.txt", r"sub\deep.txt"),
                (r"box\in.txt", r"BOX\in.txt"),
            ];
            let absent = ["gone.txt", r"box\gone.txt", r"old\x.txt"];
            let keys: Vec<String> = arrived
                .iter()
                .map(|(from, _)| *from)
                .chain(absent)
                .map(|rel| key(&at(r"s\F").join(rel)))
                .collect();
            let (store, red) = store_with(&keys);
            let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
            let src: Source = (at(r"s\F"), fs.clone(), key(&at(r"s\F")));
            transfer(
                mode,
                &[src],
                (&dest, fs),
                Some(UnattendedPolicy::KeepNewer),
                &store,
            );

            let label = format!("{mode:?} to_share={to_share}");
            let mut want: Vec<String> = arrived
                .iter()
                .map(|(_, to)| key(&dest.join("F").join(to)))
                .collect();
            for key in &want {
                assert_eq!(store.assigned_ids(key), red, "{label} {key}");
            }
            // The tags that did not follow stay where they were. A verified move that left a file
            // behind keeps the whole source, so it copies.
            let stays = match mode {
                Mode::Move => &keys[arrived.len()..],
                Mode::VerifiedMove if !to_share => &keys[arrived.len()..],
                _ => &keys[..],
            };
            want.extend(stays.iter().cloned());
            want.sort();
            let mut all = store.assigned_keys();
            all.sort();
            assert_eq!(all, want, "{label}");
        }
    }
}

/// A merge is cancelled when a few of its files have arrived: those take their tags along, and the tags of
/// the others stay. Fails when: the tags of the whole folder follow, or none does.
#[test]
fn a_cancelled_merge_tags_what_arrived_before() {
    for mode in [Mode::Copy, Mode::Move] {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join(r"s\F"), dir.path().join(r"d\F"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let names: Vec<String> = (0..60).map(|i| format!("{i:02}.txt")).collect();
        for name in &names {
            std::fs::write(from.join(name), "sent").unwrap();
        }
        let keys: Vec<String> = names.iter().map(|n| key(&from.join(n))).collect();
        let (store, _) = store_with(&keys);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let src: Source = (from.clone(), fs.clone(), key(&from));
        transfer_until(
            mode,
            &[src],
            (to.parent().unwrap(), fs),
            None,
            &store,
            &|| std::fs::read_dir(&to).unwrap().count() >= 3,
        );
        let arrived = names.iter().filter(|n| to.join(n).exists()).count();
        assert!((3..names.len()).contains(&arrived), "{mode:?} {arrived}");
        let mut want: Vec<String> = names
            .iter()
            .flat_map(|n| [from.join(n), to.join(n)])
            .filter(|at| at.exists())
            .map(|at| key(&at))
            .collect();
        want.sort();
        let mut all = store.assigned_keys();
        all.sort();
        assert_eq!(all, want, "{mode:?}");
    }
}

/// `F` with the files `names` on a server.
fn server(root: &Path, names: &[&str]) -> Arc<dyn FileSystem> {
    let mut fs = MockFileSystem::new(vec![]);
    fs.existing_paths = names.iter().map(|name| root.join(name)).collect();
    fs.mark_as_dir(root.to_path_buf());
    let rows = names
        .iter()
        .map(|name| {
            let at = root.join(name);
            fs.set_read_data(at.clone(), b"sent".to_vec());
            FileItem::new(name.to_string(), at, FileType::File, 4, None, 0)
        })
        .collect();
    fs.set_directory_listing(root.to_path_buf(), rows);
    Arc::new(fs)
}

/// `/home/F` of two servers is carried at once into a folder that has an `F` with `both.txt` and
/// `gone.txt`. Both bring a `both.txt`, which gets a new name each time; only the first still has
/// `one.txt`, and only the second `two.txt`, though both have tags for the two. Each tag goes to the file
/// of its own server. Fails when: the pairs are told apart by the path alone, the new name is not
/// followed, or a tag goes to a file that did not arrive.
#[test]
fn two_servers_with_the_same_path_keep_their_own_pairs() {
    for mode in [Mode::Copy, Mode::Move] {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().join("F");
        std::fs::create_dir(&there).unwrap();
        for name in ["both.txt", "gone.txt", "one.txt", "two.txt"] {
            std::fs::write(there.join(name), "kept").unwrap();
        }
        let root = PathBuf::from("/home/F");
        let url = |host: &str, name: &str| {
            VirtualPath::from_string(&format!("sftp://{host}/home/F{name}")).to_canonical_url()
        };
        let srcs: Vec<Source> = [
            ("a", ["both.txt", "one.txt"]),
            ("b", ["both.txt", "two.txt"]),
        ]
        .iter()
        .map(|(host, names)| (root.clone(), server(&root, names), url(host, "")))
        .collect();

        for tagged_host in ["a", "b"] {
            // Each round needs its own destination.
            if tagged_host == "b" {
                for entry in std::fs::read_dir(&there).unwrap().flatten() {
                    std::fs::remove_file(entry.path()).unwrap();
                }
                for name in ["both.txt", "gone.txt", "one.txt", "two.txt"] {
                    std::fs::write(there.join(name), "kept").unwrap();
                }
            }
            let names = ["/both.txt", "/gone.txt", "/one.txt", "/two.txt"];
            let keys = names.map(|name| url(tagged_host, name));
            let (store, red) = store_with(&keys);
            let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
            let info = transfer(mode, &srcs, (dir.path(), dest_fs), None, &store);

            let label = format!("{mode:?} {tagged_host}");
            let own = info
                .merged_arrivals
                .iter()
                .find(|m| {
                    let (_, fs, _) = &srcs[usize::from(tagged_host == "b")];
                    crate::domain::file_system::is_same_filesystem(m.fs.0.as_ref(), fs.as_ref())
                })
                .expect("its own pairs");
            assert_eq!(own.descendants.len(), 2, "{label}");
            let mut landed: Vec<String> = own.descendants.iter().map(|d| key(&d.dest)).collect();
            landed.sort();
            for name in ["both.txt", "gone.txt", "one.txt", "two.txt"] {
                assert!(
                    store.assigned_ids(&key(&there.join(name))).is_empty(),
                    "{label} {name}"
                );
            }
            let mut at_dest: Vec<String> = store
                .assigned_keys()
                .into_iter()
                .filter(|k| k.starts_with("file:"))
                .collect();
            at_dest.sort();
            assert_eq!(at_dest, landed, "{label}");
            assert_eq!(store.assigned_ids(&landed[0]), red, "{label}");
        }
    }
}

/// #3466, #3471: `F` is copied or moved to a place that has none, after `a.txt` and the folder `box`
/// were taken away from it (sent to the Recycle Bin, or deleted outside the app); their keys are still
/// in the store. Only `b.txt` gets a tag at the destination, and the keys of the gone files stay at the
/// source, so that a restored file has its tag again. Fails when: the gone sources are not asked about
/// or not read, only the row's own key is left out and not what was below a gone folder, or the keys at
/// the source are touched.
#[test]
fn a_transfer_tags_nothing_that_is_gone_from_the_source() {
    for mode in MODES {
        tags_nothing_that_is_gone(mode);
    }
}

fn tags_nothing_that_is_gone(mode: Mode) {
    let dir = tempfile::tempdir().unwrap();
    let at = |rel: &str| dir.path().join(rel);
    std::fs::create_dir_all(at(r"s\F")).unwrap();
    std::fs::create_dir_all(at("d")).unwrap();
    std::fs::write(at(r"s\F\b.txt"), "b").unwrap();
    let keys: Vec<String> = ["a.txt", "b.txt", r"box\in.txt"]
        .iter()
        .map(|rel| key(&at(r"s\F").join(rel)))
        .collect();
    let (store, red) = store_with(&keys);
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let src: Source = (at(r"s\F"), fs.clone(), key(&at(r"s\F")));
    transfer(mode, &[src], (&at("d"), fs), None, &store);

    // Only a copy leaves the key of the file that was carried.
    let mut want = vec![keys[0].clone(), keys[2].clone(), key(&at(r"d\F\b.txt"))];
    if mode == Mode::Copy {
        want.push(keys[1].clone());
    }
    want.sort();
    let mut tagged = store.assigned_keys();
    tagged.sort();
    assert_eq!(tagged, want, "{mode:?}");
    for key in &tagged {
        assert_eq!(store.assigned_ids(key), red, "{mode:?} {key}");
    }
}

/// #3466, #3471: in a folder that tells names apart by case, `a.txt` is gone and `A.txt` is there; the
/// tag of `A.txt` goes to the destination and that of `a.txt` stays. Fails when: the gone source is
/// matched with case folded, or a move asks for the rule of the folder after it took it away.
#[test]
fn a_transfer_tells_a_gone_source_from_its_case_twin() {
    for mode in MODES {
        tells_a_gone_source_from_its_case_twin(mode);
    }
}

fn tells_a_gone_source_from_its_case_twin(mode: Mode) {
    let dir = tempfile::tempdir().unwrap();
    let at = |rel: &str| dir.path().join(rel);
    std::fs::create_dir_all(at(r"s\F")).unwrap();
    std::fs::create_dir_all(at("d")).unwrap();
    if !crate::infrastructure::local_filesystem::query::set_case_sensitive(&at(r"s\F"), true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return;
    }
    std::fs::write(at(r"s\F\A.txt"), "A").unwrap();
    let keys = [key(&at(r"s\F\A.txt")), key(&at(r"s\F\a.txt"))];
    let (store, red) = store_with(&keys);
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let src: Source = (at(r"s\F"), fs.clone(), key(&at(r"s\F")));
    transfer(mode, &[src], (&at("d"), fs), None, &store);

    let tags = |rel: &str| store.assigned_ids(&key(&at(rel)));
    assert_eq!(tags(r"d\F\A.txt"), red, "{mode:?}");
    assert!(tags(r"d\F\a.txt").is_empty(), "{mode:?}");
    assert_eq!(tags(r"s\F\a.txt"), red, "{mode:?}");
    assert_eq!(
        tags(r"s\F\A.txt").is_empty(),
        mode != Mode::Copy,
        "{mode:?}"
    );
}

/// #3466, #3471: when the source cannot tell whether the file is there, its tag goes to the destination
/// as before. Fails when: an error is taken for "gone".
#[test]
fn a_transfer_keeps_the_tag_of_a_source_whose_presence_is_unknown() {
    for mode in MODES {
        keeps_the_tag_of_an_unknown_source(mode);
    }
}

fn keeps_the_tag_of_an_unknown_source(mode: Mode) {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from("/home/F");
    let url = |name: &str| {
        VirtualPath::from_string(&format!("sftp://host/home/F{name}")).to_canonical_url()
    };
    let keys = [url("/unknown.txt"), url("/gone.txt")];
    let (store, red) = store_with(&keys);
    let server = MockFileSystem::new(vec![]).presence_unknown(vec!["/home/F/unknown.txt"]);
    server.mark_as_dir(root.clone());
    server.set_directory_listing(root.clone(), Vec::new());
    let server: Arc<dyn FileSystem> = Arc::new(server);
    let disk: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let src: Source = (root, server, url(""));
    transfer(mode, &[src], (dir.path(), disk), None, &store);

    let there = |name: &str| store.assigned_ids(&key(&dir.path().join("F").join(name)));
    assert_eq!(there("unknown.txt"), red, "{mode:?}");
    assert!(there("gone.txt").is_empty(), "{mode:?}");
    assert_eq!(store.assigned_ids(&keys[1]), red, "{mode:?}");
}

/// Puts a file back as the Recycle Bin does, with its folder if a move took that away.
fn restore_file(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "back").unwrap();
}

/// Fixtures of a source restored midway: `s\G` with a file, and `s\F` with `b.txt`, but without the
/// tagged `back.txt` and `gone.txt`. Returns the store and the tag.
fn restored_midway(root: &Path) -> (TagManager, Vec<TagId>) {
    for dir in [r"s\G", r"s\F", "d"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join(r"s\G\g.txt"), "g").unwrap();
    std::fs::write(root.join(r"s\F\b.txt"), "b").unwrap();
    let keys = ["b.txt", "back.txt", "gone.txt"].map(|n| key(&root.join(r"s\F").join(n)));
    store_with(&keys)
}

/// PR #3472 review, #3471: `back.txt` is not there when the transfer starts, and is restored between its
/// two items. If its folder comes second it arrives, so it gets its tag; if the folder was already
/// carried, there is no such file at the destination, and no tag. `gone.txt` stays away and gets none.
/// Whatever does not arrive keeps its key at the source. Fails when: the destination is not looked at
/// after the transfer, or the source is asked instead.
#[test]
fn a_transfer_tags_a_file_restored_while_it_runs_only_if_it_arrived() {
    for mode in MODES {
        tags_a_restored_file_only_if_it_arrived(mode);
    }
}

fn tags_a_restored_file_only_if_it_arrived(mode: Mode) {
    for (order, arrives) in [([r"s\G", r"s\F"], true), ([r"s\F", r"s\G"], false)] {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str| dir.path().join(rel);
        let (store, red) = restored_midway(dir.path());
        // Two instances, so that the items are carried one after the other.
        let srcs: Vec<Source> = order
            .map(|rel| {
                let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
                (at(rel), fs, key(&at(rel)))
            })
            .into();
        let first = at("d").join(at(order[0]).file_name().unwrap());
        let second = at("d").join(at(order[1]).file_name().unwrap());
        // For the folder that comes first, wait until the next one has begun.
        let restored = AtomicBool::new(false);
        let restore = || {
            let begun = if arrives { &first } else { &second }.exists();
            if begun && !restored.swap(true, Ordering::SeqCst) {
                restore_file(&at(r"s\F\back.txt"));
            }
            false
        };
        let disk: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        transfer_until(mode, &srcs, (&at("d"), disk), None, &store, &restore);

        let label = format!("{mode:?} {order:?}");
        let moved = mode != Mode::Copy;
        assert!(restored.load(Ordering::SeqCst), "{label}");
        let left = at(r"s\F\back.txt").exists();
        assert_eq!(left, !(moved && arrives), "{label}");
        assert_eq!(at(r"d\F\back.txt").exists(), arrives, "{label}");
        let tagged = |rel: &str| store.assigned_ids(&key(&at(rel))) == red;
        assert!(tagged(r"d\F\b.txt"), "{label}");
        assert_eq!(tagged(r"d\F\back.txt"), arrives, "{label}");
        assert_eq!(tagged(r"s\F\back.txt"), left, "{label}");
        assert!(!tagged(r"d\F\gone.txt"), "{label}");
        assert!(tagged(r"s\F\gone.txt"), "{label}");
    }
}

/// The same where the folder of the source tells names apart by case: `BACK.txt` is restored after `F`
/// was carried with its twin `back.txt`. The destination, which ignores case, has a file for either
/// name, but it is the twin's. Fails when: the spelling at the destination is not compared.
#[test]
fn a_transfer_does_not_take_a_case_twin_for_a_restored_file() {
    for mode in MODES {
        does_not_take_a_case_twin(mode);
    }
}

fn does_not_take_a_case_twin(mode: Mode) {
    let dir = tempfile::tempdir().unwrap();
    let at = |rel: &str| dir.path().join(rel);
    for made in [r"s\F", r"s\G", "d"] {
        std::fs::create_dir_all(at(made)).unwrap();
    }
    if !crate::infrastructure::local_filesystem::query::set_case_sensitive(&at(r"s\F"), true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return;
    }
    std::fs::write(at(r"s\F\back.txt"), "twin").unwrap();
    std::fs::write(at(r"s\G\g.txt"), "g").unwrap();
    let (store, _) = store_with(&[key(&at(r"s\F\BACK.txt"))]);
    let srcs: Vec<Source> = [r"s\F", r"s\G"]
        .map(|rel| {
            let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
            (at(rel), fs, key(&at(rel)))
        })
        .into();
    let restore = || {
        if at(r"d\G").exists() {
            restore_file(&at(r"s\F\BACK.txt"));
        }
        false
    };
    let disk: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    transfer_until(mode, &srcs, (&at("d"), disk), None, &store, &restore);

    let left = std::fs::read_dir(at(r"s\F")).unwrap().count();
    assert_eq!(left, if mode == Mode::Copy { 2 } else { 1 }, "{mode:?}");
    assert!(at(r"d\F\BACK.txt").exists(), "the twin answers to the name");
    let kept = vec![key(&at(r"s\F\BACK.txt"))];
    assert_eq!(store.assigned_keys(), kept, "{mode:?}");
}

/// The same for a numbered duplicate: `back.txt` is restored when the turn of `F~2` comes, so `F~2` has
/// it and `F~1` does not. Fails when: one answer is taken for both, or the source is asked instead.
#[test]
fn a_duplicate_tags_a_file_restored_while_it_runs_only_where_it_arrived() {
    let _com = ComScope::new();
    let dir = tempfile::tempdir().unwrap();
    let at = |rel: &str| dir.path().join(rel);
    let (store, red) = restored_midway(dir.path());
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let here = VirtualPath::from_string(at("s").to_str().unwrap());
    let items: Vec<DuplicateItem> = ["F~1", "F~2"]
        .map(|name| DuplicateItem {
            source: at(r"s\F"),
            display_name: name.to_string(),
            new_name: name.to_string(),
            dest_dir: here.clone(),
        })
        .into();
    let plan = TagFollowPlan::Duplicate {
        sources: TagSourceKeys::single_fs(
            fs.clone(),
            items
                .iter()
                .map(|i| (i.source.clone(), key(&i.source)))
                .collect(),
        ),
        dest_dirs: items
            .iter()
            .map(|i| (i.source.clone(), here.clone()))
            .collect(),
    };
    let job = DuplicateJob {
        items,
        probe_sources: plan.source_probes(&store),
        fs,
        hwnd: None,
        acl: Default::default(),
    };
    let cancel = AtomicBool::new(false);
    let progress = |info: ProgressInfo| {
        if info.current_item_name == "F~2" {
            std::fs::write(at(r"s\F\back.txt"), "back").unwrap();
        }
    };
    let ctx = JobContext {
        job_id: super::super::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &KeepBoth,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).expect("the duplicate succeeds");
    let info = ctx.transfer_undo.borrow().clone().expect("the results");
    apply_all(
        &store,
        &plan.resolve_with_spans(&store, true, Some(&info)).0,
    );

    assert!(!at(r"s\F~1\back.txt").exists());
    assert!(at(r"s\F~2\back.txt").exists());
    let tags = |rel: &str| store.assigned_ids(&key(&at(rel)));
    for product in ["F~1", "F~2"] {
        assert_eq!(tags(&format!(r"s\{product}\b.txt")), red);
        assert!(tags(&format!(r"s\{product}\gone.txt")).is_empty());
    }
    assert!(tags(r"s\F~1\back.txt").is_empty());
    assert_eq!(tags(r"s\F~2\back.txt"), red);
}
