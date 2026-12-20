//! The tags of a folder that merged into an existing one (#3446): they go to what arrived, under the
//! name it arrived with, and not to a file that was there before. The results come from real jobs.

use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferSource, TransferUndoInfo};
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
use std::sync::atomic::AtomicBool;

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
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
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
    assert!(result.is_ok(), "{mode:?}: {result:?}");
    let info = ctx.transfer_undo.borrow().clone().expect("the results");
    let (recorded, _) = plan.resolve_with_spans(store, true, Some(&info));
    let unrecorded = plan.unrecorded_changes(store, Some(&info));
    apply_all(store, &recorded);
    apply_all(store, &unrecorded);
    info
}

/// `path` over `\\localhost\C$\…`, which the shell treats as another volume. `None` where the
/// administrative share cannot be reached.
fn over_the_share(path: &Path) -> Option<PathBuf> {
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

/// `F` with the files `names` on a server.
fn server(root: &Path, names: &[&str]) -> Arc<dyn FileSystem> {
    let fs = MockFileSystem::new(vec![]);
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
