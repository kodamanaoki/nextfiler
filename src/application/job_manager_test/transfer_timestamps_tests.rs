//! Copy / move preserve the modification time. For folders only when the setting is chosen
//! (#1486); for files always (#1827).
//!
//! The main part is verification using the real local FS. What is pinned here is the **fact on
//! disk** that "the modification time of the destination folder matches the source"; a mock's
//! call log can only say that "`update_timestamps` was called" — if it was called before the
//! contents were finished being written, the log is the same but the actual time reverts to the
//! transfer time.
//!
//! The route branch (`use_native_transfer`) is decided by **whether the `Arc` is the same**, so
//! sharing one `LocalFileSystem` takes the native route, and passing a separate instance takes
//! the streaming route. Both write to the real disk, so a mistake in ordering shows up directly
//! as a time discrepancy.

use super::super::{JobManager, file_op};
use crate::domain::file_system::{FileSystem, TransferSource, WritableFileSystem};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::{CapturingFileOperationNotifier, FixedChoiceDelegate};
use crate::tests::recycle_bin;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// A fixed value (around 2020-09-13) used for the source's time. It is far enough from
/// `SystemTime::now()` that "preserved" and "became the transfer time" can be told apart reliably
/// at second precision.
fn fixed_time(secs_ago: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 - secs_ago)
}

fn modified_of(fs: &LocalFileSystem, path: &Path) -> SystemTime {
    fs.read_timestamps(path)
        .unwrap_or_else(|e| panic!("cannot read the time {}: {e:?}", path.display()))
        .modified
        .unwrap_or_else(|| panic!("no modification time {}", path.display()))
}

/// Creates `top/inner/a.txt` and gives the two folders and the file separate fixed times.
///
/// The return value is the path of the top level (`top`).
fn build_source_tree(fs: &LocalFileSystem, base: &Path) -> PathBuf {
    let top = fs.create_dir(base, "top", None).expect("top");
    let inner = fs.create_dir(&top, "inner", None).expect("inner");
    let file = fs.create_file(&inner, "a.txt", None).expect("a.txt");
    std::fs::write(&file, b"hello").expect("write");
    // Set them in the order file -> inner -> outer. Writing a child advances the parent's
    // modification time, so the outer one goes last.
    fs.update_timestamps(&file, None, Some(fixed_time(100)), None, None)
        .expect("stamp file");
    fs.update_timestamps(&inner, None, Some(fixed_time(200)), None, None)
        .expect("stamp inner");
    fs.update_timestamps(&top, None, Some(fixed_time(300)), None, None)
        .expect("stamp top");
    top
}

fn sources(paths: Vec<PathBuf>, fs: &Arc<LocalFileSystem>) -> Vec<TransferSource> {
    let fs: Arc<dyn FileSystem> = fs.clone();
    TransferSource::all_from(paths, Vec::new(), &fs)
}

/// Submits one transfer and waits for completion. Passing the same `Arc` as `src_fs` and
/// `dest_fs` gives the native route; passing separate instances gives the streaming route.
fn run_transfer(
    is_move: bool,
    src_fs: &Arc<LocalFileSystem>,
    dest_fs: &Arc<LocalFileSystem>,
    top: &Path,
    dest: &Path,
    preserve: bool,
) {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());
    let items = sources(vec![top.to_path_buf()], src_fs);
    let dest_fs: Arc<dyn FileSystem> = dest_fs.clone();
    if is_move {
        service.request_move_items(
            items,
            dest.to_path_buf(),
            dest_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::MOVE_ITEMS);
    } else {
        service.request_copy_items(
            items,
            dest.to_path_buf(),
            dest_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);
    }
    let completions = notifier.completions.lock().unwrap();
    assert!(
        completions.iter().all(|(_, r)| r.is_ok()),
        "the transfer failed: {completions:?}"
    );
}

// -------------------------------------------------------------------------
// Native route (same instance = a transfer left to the shell)
// -------------------------------------------------------------------------

/// **This is the core of #1486.** In a local-to-local copy, the modification time of the created
/// folder matches the source. Nested folders are checked, not only the top level — the shell's
/// `PostCopyItem` arrives in parent -> child order, so whether the nested ones are also restored
/// correctly is a separate fact.
#[test]
fn native_copy_restores_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(false, &fs, &fs, &top, &dest, true);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    assert!(
        d_inner.join("a.txt").exists(),
        "the contents were not carried"
    );
    assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&fs, &d_inner), fixed_time(200));
    // The OS preserves a file's modification time to begin with (this holds regardless of this
    // feature).
    assert_eq!(modified_of(&fs, &d_inner.join("a.txt")), fixed_time(100));
}

const GUESTS: &str = "*S-1-5-32-546";

fn icacls(path: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("icacls")
        .arg(path)
        .args(args)
        .output();
    let out = out.expect("icacls");
    assert!(out.status.success(), "{path:?} {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Whether the folder itself gives the Guests group rights (the folders around it do not).
fn guests_may_enter(path: &Path) -> bool {
    icacls(path, &["/findsid", GUESTS]).contains(&*path.to_string_lossy())
}

/// How [`merge_two_folders`] carries the folders.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Merge {
    Copy,
    Move,
    /// A move that compares before deleting, to `\\localhost\C$\…`, which counts as another volume.
    VerifiedMove,
}

/// Carries two folders `top` together, which merges them into `dst\top` (#3388). Both `top` and
/// `inner` of the first one have rights of their own. `n` is a file in the first and a folder in the
/// second. Returns `None` where the administrative share cannot be reached.
fn merge_two_folders(
    fs: &Arc<LocalFileSystem>,
    root: &Path,
    how: Merge,
    acl: crate::domain::acl::AclAction,
) -> Option<PathBuf> {
    let mut dest = root.join("dst");
    let x = fs.create_dir(root, "x", None).expect("x");
    let y = fs.create_dir(root, "y", None).expect("y");
    let first = build_source_tree(fs, &x);
    std::fs::write(first.join("n"), b"file").expect("write");
    let second = build_source_tree(fs, &y);
    for name in ["only", "n"] {
        std::fs::create_dir(second.join(name)).expect("folder");
        std::fs::write(second.join(name).join("b.txt"), b"b").expect("write");
        fs.update_timestamps(&second.join(name), None, Some(fixed_time(400)), None, None)
            .expect("stamp");
    }
    for dir in [&first, &first.join("inner")] {
        icacls(dir, &["/grant", &format!("{GUESTS}:(R)")]);
    }
    for (dir, secs) in [(&first, 300), (&second, 500)] {
        fs.update_timestamps(dir, None, Some(fixed_time(secs)), None, None)
            .expect("stamp");
    }
    if how == Merge::VerifiedMove {
        let text = dest.to_str()?.to_owned();
        let (drive, rest) = text.split_once(":\\")?;
        dest = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
        if !dest.is_dir() {
            eprintln!("skipped: the administrative share cannot be reached");
            return None;
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());
    let items = sources(vec![first, second], fs);
    let behavior = crate::application::job_manager::TransferBehavior {
        preserve_dir_timestamps: true,
        acl,
        unattended: Some(crate::domain::job_ui::UnattendedPolicy::Overwrite),
        verify: how == Merge::VerifiedMove,
        ..Default::default()
    };
    if how == Merge::Copy {
        service.request_copy_items(items, dest.clone(), fs.clone(), None, behavior);
        notifier.wait_for_completion(file_op::COPY_ITEMS);
    } else {
        service.request_move_items(items, dest.clone(), fs.clone(), None, behavior);
        notifier.wait_for_completion(file_op::MOVE_ITEMS);
    }
    assert!(dest.join(r"top\only\b.txt").exists());
    Some(dest.join("top"))
}

/// The merged folders are not destinations of their own, but what follows a transfer reaches them.
///
/// Fails when: `merged_folders` is not passed on by one of the three routes, or a time lands on the
/// file that took the name of a folder.
#[test]
fn folders_merged_by_the_transfer_keep_their_times() {
    for how in [Merge::Copy, Merge::Move, Merge::VerifiedMove] {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = Arc::new(LocalFileSystem::new());
        fs.create_dir(temp.path(), "dst", None).expect("dst");
        let acl = crate::domain::acl::AclAction::SystemDefault;
        let Some(top) = merge_two_folders(&fs, temp.path(), how, acl) else {
            continue;
        };
        assert_eq!(modified_of(&fs, &top), fixed_time(300), "{how:?}");
        assert_eq!(modified_of(&fs, &top.join("inner")), fixed_time(200));
        assert_eq!(modified_of(&fs, &top.join("only")), fixed_time(400));
        assert!(top.join("n").is_file());
        assert_ne!(modified_of(&fs, &top.join("n")), fixed_time(400));
        // The first folder is empty after a move; the verified one keeps the source it took apart.
        let kept = temp.path().join(r"x\top").exists();
        assert_eq!(kept, how != Merge::Move, "{how:?}");
    }
}

/// Fails when: a move within the volume leaves the access rights of a folder it takes apart behind
/// (a renamed folder keeps them), at the top or below, or `copy_acl = "preserve"` misses the folder.
#[test]
fn folders_merged_by_the_transfer_keep_their_access_rights() {
    use crate::domain::acl::AclAction;
    for (how, acl, top_has, inner_has) in [
        (Merge::Move, AclAction::SystemDefault, true, true),
        (Merge::Move, AclAction::PreserveAcrossVolumes, true, true),
        (Merge::Move, AclAction::ReinheritAtDest, false, true),
        (Merge::Copy, AclAction::SystemDefault, false, false),
        (Merge::Copy, AclAction::PreserveFromSource, true, false),
    ] {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = Arc::new(LocalFileSystem::new());
        fs.create_dir(temp.path(), "dst", None).expect("dst");
        let top = merge_two_folders(&fs, temp.path(), how, acl.clone()).expect("merged");
        let got = (guests_may_enter(&top), guests_may_enter(&top.join("inner")));
        assert_eq!(got, (top_has, inner_has), "{how:?} {acl:?}");
    }
}

/// Fails when: the access rights of a folder that was at the destination before are rewritten.
#[test]
fn a_folder_that_was_there_before_the_merge_keeps_its_own_access_rights() {
    use crate::domain::acl::AclAction;
    for (how, acl) in [
        (Merge::Copy, AclAction::PreserveFromSource),
        (Merge::Move, AclAction::SystemDefault),
    ] {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = Arc::new(LocalFileSystem::new());
        std::fs::create_dir_all(temp.path().join(r"dst\top")).expect("dst");
        let top = merge_two_folders(&fs, temp.path(), how, acl).expect("merged");
        assert!(!guests_may_enter(&top), "{how:?}");
    }
}

/// Control. With the setting off, the time becomes the transfer time as before. **Without this
/// check, the test above would pass even if the implementation did nothing** (confirming that
/// there is no route by which the source and the destination happen to get the same value).
#[test]
fn native_copy_leaves_folder_modified_times_when_disabled() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(false, &fs, &fs, &top, &dest, false);

    let d_top = dest.join("top");
    assert_ne!(modified_of(&fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
}

/// A move within the same volume has the OS re-link the item together with its time (measured).
/// This pins that even with the setting on, it **only rewrites the same value** and breaks
/// nothing. If the approach of writing the time taken before the transfer to the destination
/// works the wrong way (failing to take it and writing an empty value, or writing to a
/// different item), the time breaks here.
#[test]
fn native_move_within_volume_keeps_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let fs = Arc::new(LocalFileSystem::new());
    let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&fs, &src_root);

    run_transfer(true, &fs, &fs, &top, &dest, true);

    let d_top = dest.join("top");
    assert!(!top.exists(), "the source remains = it was not moved");
    assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
}

// -------------------------------------------------------------------------
// Streaming route (separate instances = treated as cross-FS)
// -------------------------------------------------------------------------

/// A streaming copy (the route taken by cloud / archive / connection destinations) gives the
/// same result.
///
/// **This single test is the teeth of "set it after the contents are written"** (the point of
/// #1486). If an implementation set the time right after `create_dir` inside the loop of
/// `copy_one_item`, writing a child right after that would advance the parent's modification
/// time, and the expected values of `top` and `inner` would drift to the transfer time and fail.
#[test]
fn streaming_copy_restores_folder_modified_times() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    // A separate instance makes `is_same_filesystem` (ptr_eq) false, which sends it to the
    // streaming route.
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, true);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    assert!(
        d_inner.join("a.txt").exists(),
        "the contents were not carried"
    );
    assert_eq!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&dest_fs, &d_inner), fixed_time(200));
}

/// Also preserved by a move on the streaming route (the form that copies and then deletes the
/// source).
///
/// A move **has the source gone by the time it finishes carrying**, so where the time is taken
/// matters. This route takes it from `get_item` during the copy, so it is obtained while the
/// source still remains.
#[test]
fn streaming_move_restores_folder_modified_times() {
    let _com = ComScope::new();
    // Deleting the source is done by the job internally by **sending it to the Recycle Bin**.
    // The sweep of `temp_dir` takes care of it (#1920 / #1929).
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(true, &src_fs, &dest_fs, &top, &dest, true);

    let d_top = dest.join("top");
    assert!(!top.exists(), "the source remains = it was not moved");
    assert_eq!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_eq!(modified_of(&dest_fs, &d_top.join("inner")), fixed_time(200));
}

/// Control. The streaming route also behaves as before with the setting off.
#[test]
fn streaming_copy_leaves_folder_modified_times_when_disabled() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, false);

    let d_top = dest.join("top");
    assert_ne!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&dest_fs, &d_top.join("inner")), fixed_time(200));
}

// -------------------------------------------------------------------------
// The modification time of files (#1827) — always preserved, regardless of settings
// -------------------------------------------------------------------------

/// Creates a single file at the source and gives it a fixed modification time.
fn build_source_file(fs: &LocalFileSystem, dir: &Path, name: &str, body: &[u8]) -> PathBuf {
    let file = fs.create_file(dir, name, None).expect("create_file");
    std::fs::write(&file, body).expect("write");
    fs.update_timestamps(&file, None, Some(fixed_time(100)), None, None)
        .expect("stamp file");
    file
}

/// Goes through the streaming route by calling `cross_fs_copy_items` directly.
///
/// For tests that want to swap the conflict response. Via a job ([`run_transfer`]) the response
/// of the overwrite dialog cannot be injected, so overwrite / save-under-another-name are driven
/// from here.
fn stream_copy(
    srcs: Vec<PathBuf>,
    src_fs: &Arc<LocalFileSystem>,
    dest: &Path,
    dest_fs: &Arc<LocalFileSystem>,
    choice: OverwriteChoice,
) {
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let src_dyn: Arc<dyn FileSystem> = src_fs.clone();
    let dest_dyn: Arc<dyn FileSystem> = dest_fs.clone();
    let (_outcomes, _unfinished, result) = super::super::cross_fs_copy_items(
        srcs,
        None,
        None,
        src_dyn,
        dest.to_path_buf(),
        dest_dyn,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result.expect("the streaming copy failed");
}

/// **This is the core of #1827.** Even on the streaming route taken by cloud / archive /
/// connection -> local, the modification time of the file matches the source.
///
/// This can only be seen through the values on the real disk. Even for an implementation that
/// sets the time before dropping the write handle, the call log of `update_timestamps` is the
/// same, and **the time is reverted to the transfer time at close**.
#[test]
fn streaming_copy_restores_file_modified_time() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"hello");

    run_transfer(false, &src_fs, &dest_fs, &file, &dest, false);

    assert_eq!(modified_of(&dest_fs, &dest.join("a.txt")), fixed_time(100));
}

/// The same holds for empty contents. This goes through the route where the write loop never
/// runs even once (`read` returns 0 immediately).
#[test]
fn streaming_copy_restores_file_modified_time_for_an_empty_file() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "empty.bin", b"");

    run_transfer(false, &src_fs, &dest_fs, &file, &dest, false);

    assert_eq!(
        modified_of(&dest_fs, &dest.join("empty.bin")),
        fixed_time(100)
    );
}

/// Also preserved by a move on the streaming route.
#[test]
fn streaming_move_restores_file_modified_time() {
    let _com = ComScope::new();
    // Deleting the source is done by the job internally by **sending it to the Recycle Bin**.
    // The sweep of `temp_dir` takes care of it (#1920 / #1929).
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"hello");

    run_transfer(true, &src_fs, &dest_fs, &file, &dest, false);

    assert!(!file.exists(), "the source remains = it was not moved");
    assert_eq!(modified_of(&dest_fs, &dest.join("a.txt")), fixed_time(100));
}

/// The teeth for being **independent of the folder setting (`preserve_dir_timestamps`)**.
///
/// With the setting off the folder's time stays at the transfer time, yet within the same
/// transfer only the files are preserved. An implementation that makes the file side piggyback
/// on this setting fails this test.
#[test]
fn streaming_copy_restores_file_time_even_when_the_folder_setting_is_off() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let top = build_source_tree(&src_fs, &src_root);

    run_transfer(false, &src_fs, &dest_fs, &top, &dest, false);

    let d_top = dest.join("top");
    let d_inner = d_top.join("inner");
    // The folder stays at the transfer time because the setting is off.
    assert_ne!(modified_of(&dest_fs, &d_top), fixed_time(300));
    assert_ne!(modified_of(&dest_fs, &d_inner), fixed_time(200));
    // The file inside the nesting is preserved.
    assert_eq!(
        modified_of(&dest_fs, &d_inner.join("a.txt")),
        fixed_time(100)
    );
}

/// The source's time is applied to a destination written by overwrite as well.
///
/// The existing file's time is set up to **differ from both the source and the transfer time**,
/// so "did nothing" (the existing time remains) can be told apart from "wrote it back".
#[test]
fn streaming_copy_restores_file_modified_time_on_overwrite() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"new");
    // Place at the destination a same-named file that has a different time.
    let existing = dest_fs.create_file(&dest, "a.txt", None).expect("existing");
    std::fs::write(&existing, b"old").expect("write existing");
    dest_fs
        .update_timestamps(&existing, None, Some(fixed_time(900)), None, None)
        .expect("stamp existing");

    stream_copy(
        vec![file],
        &src_fs,
        &dest,
        &dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(std::fs::read(&existing).expect("read"), b"new");
    assert_eq!(modified_of(&dest_fs, &existing), fixed_time(100));
}

/// With save-under-another-name (`KeepBoth`), the source's time is applied to **the side that
/// was newly written**, and the existing one remains as it is.
///
/// An implementation that builds the write-back target with `join_child(dest_dir, item.name)`
/// (i.e. the source's name) would rewrite the time of the existing `a.txt`. This is the control
/// that rejects that.
#[test]
fn streaming_copy_stamps_the_new_name_on_keep_both() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let src_fs = Arc::new(LocalFileSystem::new());
    let dest_fs = Arc::new(LocalFileSystem::new());
    let src_root = src_fs.create_dir(temp.path(), "src", None).expect("src");
    let dest = dest_fs.create_dir(temp.path(), "dst", None).expect("dst");
    let file = build_source_file(&src_fs, &src_root, "a.txt", b"new");
    let existing = dest_fs.create_file(&dest, "a.txt", None).expect("existing");
    std::fs::write(&existing, b"old").expect("write existing");
    dest_fs
        .update_timestamps(&existing, None, Some(fixed_time(900)), None, None)
        .expect("stamp existing");

    stream_copy(
        vec![file],
        &src_fs,
        &dest,
        &dest_fs,
        OverwriteChoice::KeepBoth,
    );

    let renamed = dest.join("a~1.txt");
    assert!(renamed.exists(), "it was not written under another name");
    assert_eq!(modified_of(&dest_fs, &renamed), fixed_time(100));
    // The existing one is not touched.
    assert_eq!(std::fs::read(&existing).expect("read"), b"old");
    assert_eq!(modified_of(&dest_fs, &existing), fixed_time(900));
}

// -------------------------------------------------------------------------
// The two gates that suppress writing back a file's time (#1827)
// -------------------------------------------------------------------------

/// For either gate, the result on the real disk can be indistinguishable from "preserved" (for
/// example when the transfer time and the source's time happen to be close). Here the mock's
/// call log is used to check **whether `update_timestamps` was called** itself.
mod file_gates {
    use super::*;
    use crate::domain::file_system::TimestampSupport;
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;

    fn stamped_calls(calls: Vec<CallLog>) -> Vec<PathBuf> {
        calls
            .into_iter()
            .filter_map(|c| match c {
                CallLog::UpdateTimestamps(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    fn copy_one_mock_file(src: MockFileSystem, dest_inner: Arc<MockFileSystem>) -> Vec<PathBuf> {
        let file = PathBuf::from("C:\\src\\a.txt");
        src.set_read_data(file.clone(), b"hello".to_vec());
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = dest_inner.clone();
        let (_outcomes, _unfinished, result) = super::super::super::cross_fs_copy_items(
            vec![file],
            None,
            None,
            src_fs,
            PathBuf::from("C:\\dst"),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("copy failed");
        stamped_calls(dest_inner.get_calls())
    }

    /// Positive control. When the destination accepts it and the source has a time, it is
    /// called **exactly once, on the destination that was written**.
    #[test]
    fn a_capable_dest_is_stamped_once_on_the_written_path() {
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let dest =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));

        assert_eq!(
            copy_one_mock_file(src, dest),
            vec![PathBuf::from("C:\\dst\\a.txt")]
        );
    }

    /// Gate 1: if the destination does not accept rewriting the time (an FS that declares
    /// `TimestampSupport::None`; which ones those are is in §4.3 of
    /// `docs/dev/specs/ui/dialogs/properties.md`), it is never called.
    #[test]
    fn a_dest_that_cannot_change_timestamps_is_never_asked() {
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let dest = Arc::new(MockFileSystem::new(vec![]));

        assert!(copy_one_mock_file(src, dest).is_empty());
    }

    /// Gate 2: if the source returns no modification time (an FS whose enumeration has no time),
    /// nothing is written. Filling in `SystemTime::now()` or the like here would put a **false
    /// time** on the destination.
    #[test]
    fn a_source_without_a_modified_time_is_left_alone() {
        let src = MockFileSystem::new(vec![]);
        let dest =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));

        assert!(copy_one_mock_file(src, dest).is_empty());
    }
}

// -------------------------------------------------------------------------
// Write back only after the writer has been dropped (#1827)
// -------------------------------------------------------------------------

/// **When `flush()` returns, the destination's entity is not necessarily finalized.**
/// `DropboxWriter` finalizes the upload session in `Drop` (`finish(false)`; #1080).
///
/// On the local FS, reversing this order does not change the result (measured: calling
/// `SetFileTime` through another handle while the `File` is still open is not reverted at
/// close), so a mistake in ordering slips through a real-disk test. Here a **destination whose
/// entity appears only at `Drop`** is placed, and only that one point is measured.
mod writer_lifetime {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{
        FileItem, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// A destination FS where the write is finalized at `Drop`. `flush()` finalizes nothing.
    struct LateFinalizingFs {
        inner: Arc<MockFileSystem>,
        /// Destinations whose entity has been finalized.
        finalized: Arc<Mutex<HashSet<PathBuf>>>,
        /// `(destination, whether it was finalized at that point)` for each `update_timestamps`
        /// call.
        stamps: Mutex<Vec<(PathBuf, bool)>>,
    }

    /// A writer that "finalizes" the destination only at `Drop` (equivalent to Dropbox's
    /// `finish(false)`).
    struct LateWriter {
        path: PathBuf,
        finalized: Arc<Mutex<HashSet<PathBuf>>>,
    }

    impl std::io::Write for LateWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            // **Nothing is finalized here.** That is the whole point of this mock.
            Ok(())
        }
    }

    impl Drop for LateWriter {
        fn drop(&mut self) {
            self.finalized.lock().unwrap().insert(self.path.clone());
        }
    }

    impl FileSystem for LateFinalizingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
            Some(self)
        }
    }

    impl WritableFileSystem for LateFinalizingFs {
        fn open_write(
            &self,
            path: &Path,
            _size_hint: Option<u64>,
            _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            Ok(Box::new(LateWriter {
                path: path.to_path_buf(),
                finalized: self.finalized.clone(),
            }))
        }

        fn update_timestamps(
            &self,
            path: &Path,
            _created: Option<SystemTime>,
            _modified: Option<SystemTime>,
            _accessed: Option<SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            let done = self.finalized.lock().unwrap().contains(path);
            self.stamps.lock().unwrap().push((path.to_path_buf(), done));
            Ok(())
        }

        fn timestamp_change_support(&self) -> TimestampSupport {
            TimestampSupport::ModifiedOnly
        }

        // ─── The rest is unused by this test. Delegate to the inner mock ───
        fn create_dir_impl(
            &self,
            path: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_dir(path, name, owner)
        }
        fn create_file(
            &self,
            dir: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_file(dir, name, owner)
        }
        fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
            self.inner.set_attributes(path, attributes)
        }
        fn rename(
            &self,
            target: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.inner.rename(target, new_name, owner)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            names: Option<&[String]>,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TrashedItem>, AppError> {
            self.inner
                .delete_items(paths, names, owner, progress, cancel)
        }
        fn copy_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.copy_items(
                srcs, names, dest_names, dest, owner, conflict, progress, cancel,
            )
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.move_items(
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
            self.inner
                .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
        }
    }

    /// The time must be written **after** the destination has been finalized.
    ///
    /// If the implementation writes back before `drop(writer)`, the recorded finalized flag
    /// becomes `false`.
    #[test]
    fn the_stamp_lands_after_the_writer_is_dropped() {
        let stamp = fixed_time(100);
        let src = MockFileSystem::new(vec![]).item_last_modified(stamp);
        let file = PathBuf::from("C:\\src\\a.txt");
        src.set_read_data(file.clone(), b"hello".to_vec());

        let dest = Arc::new(LateFinalizingFs {
            inner: Arc::new(MockFileSystem::new(vec![])),
            finalized: Arc::new(Mutex::new(HashSet::new())),
            stamps: Mutex::new(Vec::new()),
        });

        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = dest.clone();
        let (_outcomes, _unfinished, result) = super::super::super::cross_fs_copy_items(
            vec![file],
            None,
            None,
            src_fs,
            PathBuf::from("C:\\dst"),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("copy failed");

        let stamps = dest.stamps.lock().unwrap().clone();
        assert_eq!(
            stamps,
            vec![(PathBuf::from("C:\\dst\\a.txt"), true)],
            "the time should be written after the destination is finalized; got: {stamps:?}"
        );
    }
}

// -------------------------------------------------------------------------
// Unit verification of the collect / apply helpers
// -------------------------------------------------------------------------

mod helpers {
    use super::*;
    use crate::application::job_manager::transfer_timestamps::{
        collect_source_dir_times, dest_accepts_timestamps, dest_addressable_by_path,
        resolve_dest_paths,
    };
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileItem, ListingSink, TimestampSupport};
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A source FS that records whether `list_directory` received the cancel token, and **only
    /// when it did** simulates "pressed in the middle of enumeration" by returning
    /// `OperationCancelled`.
    ///
    /// When the token was forgotten (`None`) it returns the children normally, so **in an
    /// implementation where the token does not arrive, the traversal goes on into the
    /// descendants** — that is what this mock detects. The real FS (`LocalFileSystem`) does the
    /// same at a batch boundary (`FindClose` and then `OperationCancelled`).
    struct CancelProbeFs {
        inner: Arc<MockFileSystem>,
        seen: Mutex<Vec<bool>>,
    }

    impl CancelProbeFs {
        fn new(inner: Arc<MockFileSystem>) -> Self {
            Self {
                inner,
                seen: Mutex::new(Vec::new()),
            }
        }
        /// For each `list_directory` call, "whether the token was `Some`".
        fn seen_tokens(&self) -> Vec<bool> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl FileSystem for CancelProbeFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.seen.lock().unwrap().push(cancel.is_some());
            if let Some(token) = cancel {
                // "The user pressed it during this enumeration." The real FS behaves this way at a
                // batch boundary.
                token.store(true, Ordering::Relaxed);
                return Err(AppError::OperationCancelled);
            }
            self.inner.list_directory(path, sink, None)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
    }

    /// Collection puts **the parent always before its children** (on the premise that the apply
    /// side walks it in reverse and handles the deeper ones first). Files are not included.
    #[test]
    fn collect_orders_parents_before_children_and_skips_files() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let top = build_source_tree(&fs, temp.path());

        let times = collect_source_dir_times(&fs, &top, None);
        let rels: Vec<Vec<String>> = times.iter().map(|t| t.rel.clone()).collect();
        assert_eq!(
            rels,
            vec![Vec::<String>::new(), vec!["inner".to_string()]],
            "the origin itself -> the folders below it, in that order, and the file (a.txt) is not included"
        );
        assert_eq!(times[0].modified, fixed_time(300));
        assert_eq!(times[1].modified, fixed_time(200));
    }

    /// Collection stops on cancellation. It is preprocessing that runs before a single byte of
    /// the transfer moves, so if it cannot stop here, in a deep tree "pressing cancel leaves the
    /// progress dialog unresponsive".
    #[test]
    fn collect_stops_on_cancellation() {
        use std::sync::atomic::AtomicBool;

        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let top = build_source_tree(&fs, temp.path());

        let cancelled = AtomicBool::new(true);
        let times = collect_source_dir_times(&fs, &top, Some(&cancelled));
        // Only the origin itself (taken before enumeration) remains, and it does not descend into
        // `inner` below it.
        assert_eq!(times.len(), 1);
        assert!(times[0].rel.is_empty());
    }

    /// **Cancellation reaches `list_directory`** (review P2).
    ///
    /// Checking only at folder boundaries does not return until that single enumeration finishes
    /// for a **single folder** with many items. The `collect_stops_on_cancellation` above is a
    /// case where the flag is already set before the call, so it cannot tell this route apart.
    ///
    /// [`CancelProbeFs`] simulates "pressed during enumeration" by returning
    /// `OperationCancelled` only when it is given the token, and returns the children normally
    /// otherwise. Therefore **if the token is forgotten, the children are collected too and this
    /// test fails**.
    #[test]
    fn collect_hands_the_cancellation_token_to_list_directory() {
        use std::sync::atomic::AtomicBool;

        let top = PathBuf::from("C:\\src\\top");
        let child = PathBuf::from("C:\\src\\top\\child");
        let inner = MockFileSystem::new(vec![]).item_last_modified(fixed_time(300));
        inner.mark_as_dir(top.clone());
        inner.mark_as_dir(child.clone());
        inner.set_directory_listing(
            top.clone(),
            vec![crate::domain::file_system::FileItem::new(
                "child".to_string(),
                child.clone(),
                crate::domain::file_system::FileType::Directory,
                0,
                Some(fixed_time(200)),
                0,
            )],
        );
        inner.set_directory_listing(child.clone(), vec![]);

        let fs = CancelProbeFs::new(Arc::new(inner));
        let token = AtomicBool::new(false);
        let times = collect_source_dir_times(&fs, &top, Some(&token));

        assert_eq!(
            fs.seen_tokens(),
            vec![true],
            "the cancel token was not passed to list_directory"
        );
        assert_eq!(
            times.len(),
            1,
            "enumeration was cut off midway, yet the descendants were collected"
        );
        assert!(times[0].rel.is_empty());
    }

    /// If the origin is a file, nothing is collected (so there is no waste when the copy target
    /// is a single file).
    #[test]
    fn collect_returns_nothing_for_a_file() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let file = fs
            .create_file(temp.path(), "lone.txt", None)
            .expect("create");

        assert!(collect_source_dir_times(&fs, &file, None).is_empty());
    }

    /// A relative segment list is resolved through [`join_child`]. The query of an https:// URL
    /// **stays at the end** — with a naive `Path::join` the child would be appended after the
    /// query and point to a different place (#1804).
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    #[test]
    fn resolve_dest_paths_joins_through_the_boundary_rule() {
        use crate::application::job_manager::transfer_timestamps::SourceDirTime;
        let times = vec![
            SourceDirTime {
                rel: Vec::new(),
                modified: fixed_time(1),
            },
            SourceDirTime {
                rel: vec!["a".to_string(), "b".to_string()],
                modified: fixed_time(2),
            },
        ];
        let resolved =
            resolve_dest_paths(Path::new("https://example.com/dav/dest?token=x"), &times);
        assert_eq!(
            resolved[0].0,
            PathBuf::from("https://example.com/dav/dest?token=x")
        );
        assert_eq!(
            resolved[1].0,
            PathBuf::from("https://example.com/dav/dest/a/b?token=x")
        );
    }

    /// The capability decision looks at [`TimestampSupport`] alone.
    #[test]
    fn dest_capability_is_read_from_the_declaration() {
        let none = MockFileSystem::new(vec![]);
        assert!(!dest_accepts_timestamps(&none));
        let modified_only =
            MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        assert!(dest_accepts_timestamps(&modified_only));
        let all = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::All);
        assert!(dest_accepts_timestamps(&all));
    }

    /// Application goes **from the deeper ones first**. Rewriting a child's time does not move
    /// the parent's modification time, so even in the reverse order the result on the real disk
    /// does not change — so this rule can only be pinned by **looking directly at the call
    /// order**. It has the same shape as a test slipping past a defensive arm made unreachable by
    /// normalization, so only here it is pinned with the call log.
    #[test]
    fn apply_writes_deepest_first() {
        use crate::application::job_manager::transfer_timestamps::apply_modified;
        use crate::tests::mocks::CallLog;

        let fs = MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly);
        // Pass them in the same order as collection (parent first).
        let pairs = vec![
            (PathBuf::from("C:\\dst\\top"), fixed_time(300)),
            (PathBuf::from("C:\\dst\\top\\inner"), fixed_time(200)),
            (PathBuf::from("C:\\dst\\top\\inner\\deep"), fixed_time(100)),
        ];
        apply_modified(&fs, &pairs);

        let touched: Vec<PathBuf> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::UpdateTimestamps(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            touched,
            vec![
                PathBuf::from("C:\\dst\\top\\inner\\deep"),
                PathBuf::from("C:\\dst\\top\\inner"),
                PathBuf::from("C:\\dst\\top"),
            ]
        );
    }

    /// A destination that does not accept time changes is never touched (the cloud is best
    /// effort).
    #[test]
    fn apply_does_nothing_when_the_dest_cannot_change_timestamps() {
        use crate::application::job_manager::transfer_timestamps::apply_modified;

        let fs = MockFileSystem::new(vec![]);
        apply_modified(&fs, &[(PathBuf::from("C:\\dst\\top"), fixed_time(300))]);
        assert!(fs.get_calls().is_empty());
    }

    /// The collected times can be written to the destination **even after the source is gone**.
    /// This is exactly the reason the native route collects them before the transfer — a move has
    /// no source by the time it finishes carrying, and cannot re-read it afterwards.
    #[test]
    fn captured_times_survive_the_source_disappearing() {
        let _com = ComScope::new();
        let temp = recycle_bin::temp_dir();
        let fs = LocalFileSystem::new();
        let src_root = fs.create_dir(temp.path(), "src", None).expect("src");
        let top = build_source_tree(&fs, &src_root);

        let times = collect_source_dir_times(&fs, &top, None);
        std::fs::remove_dir_all(&src_root).expect("remove the source");
        assert!(!top.exists());

        // Prepare a tree of the same shape on the destination side (in place of a transfer) and
        // write back to it.
        let d_top = fs.create_dir(temp.path(), "top", None).expect("d_top");
        fs.create_dir(&d_top, "inner", None).expect("d_inner");
        let pairs = resolve_dest_paths(&d_top, &times);
        crate::application::job_manager::transfer_timestamps::apply_modified(&fs, &pairs);

        assert_eq!(modified_of(&fs, &d_top), fixed_time(300));
        assert_eq!(modified_of(&fs, &d_top.join("inner")), fixed_time(200));
    }

    /// An ID-based FS cannot point at a child with a relative segment list = the native route
    /// does no up-front collection. (The streaming route has the return value of `create_dir`,
    /// so it is not subject to this restriction.)
    #[test]
    fn id_based_dest_is_not_addressable_by_relative_path() {
        let path_based = MockFileSystem::new(vec![]);
        assert!(dest_addressable_by_path(&path_based));
        // Flat-id kinds (equivalent to Box / GD) make `requires_create_before_write()` true.
        let id_based = MockFileSystem::new(vec![]).with_flat_id_children("gdrive://root", vec![]);
        assert!(!dest_addressable_by_path(&id_based));
    }
}

// -------------------------------------------------------------------------
// The route where the destination FS reproduced the hierarchy (#1854)
// -------------------------------------------------------------------------

/// For an FS whose server-side transfer does not accept folders (Google Drive), the common layer
/// **creates the container and copies what is below it** (#1844). Only the FS itself knows the
/// container's real id, so it cannot be written back from the pre-scan —
/// `dest_addressable_by_path` is false, and the scan itself does not run at all.
///
/// What is measured here is the single point that **the gate is the setting**. The FS returns
/// the values obtainable with zero round trips unconditionally, so it must be the job layer that
/// decides "whether to write back". If an implementation wrote back even with the setting OFF,
/// only this feature would take effect on Google Drive on its own.
mod reproduced_dirs {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{
        FileItem, NativeCopyOutcome, ProgressInfo, TimestampSupport, TransferDest, TrashedItem,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Mutex;

    /// A destination FS that reports the "reproduced container" on every copy (equivalent to
    /// Google Drive).
    struct ReproducingFs {
        inner: Arc<MockFileSystem>,
        /// The `(real id, source's modification time)` that `copy_items_partial` returns. Parents
        /// come before children.
        reproduced: Vec<(PathBuf, SystemTime)>,
        /// The `(destination, modification time)` of each `update_timestamps` call, in call
        /// order.
        stamps: Mutex<Vec<(PathBuf, Option<SystemTime>)>>,
    }

    impl FileSystem for ReproducingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
            Some(self)
        }
    }

    impl WritableFileSystem for ReproducingFs {
        fn copy_items_partial(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
            _collect_verify_pairs: bool,
        ) -> (NativeCopyOutcome, Result<(), AppError>) {
            (
                NativeCopyOutcome {
                    // The real destination cannot be captured (not an Undo target). **Even if one
                    // side is empty, the other is still returned.**
                    dests: Vec::new(),
                    reproduced_dir_times: self.reproduced.clone(),
                    unfinished: Vec::new(),
                    verify_pairs: None,
                    server_copied: None,
                    merged_folders: Vec::new(),
                    changed_folders: false,
                    exact_opened: Vec::new(),
                    merged_arrivals: Vec::new(),
                },
                Ok(()),
            )
        }

        fn update_timestamps(
            &self,
            path: &Path,
            _created: Option<SystemTime>,
            modified: Option<SystemTime>,
            _accessed: Option<SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.stamps
                .lock()
                .unwrap()
                .push((path.to_path_buf(), modified));
            Ok(())
        }

        fn timestamp_change_support(&self) -> TimestampSupport {
            TimestampSupport::ModifiedOnly
        }

        /// A flat-id kind (equivalent to Google Drive) = it cannot point at a child with a
        /// relative segment list. The pre-scan side (`capture_native_dir_times`) closes here, so
        /// only the reproduction route gets into the record.
        fn requires_create_before_write(&self) -> bool {
            true
        }

        // ─── The rest is unused by this test. Delegate to the inner mock ───
        fn open_write(
            &self,
            path: &Path,
            size_hint: Option<u64>,
            progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            self.inner.open_write(path, size_hint, progress, cancel)
        }
        fn create_dir_impl(
            &self,
            path: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_dir(path, name, owner)
        }
        fn create_file(
            &self,
            dir: &Path,
            name: &str,
            owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            self.inner.create_file(dir, name, owner)
        }
        fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
            self.inner.set_attributes(path, attributes)
        }
        fn rename(
            &self,
            target: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.inner.rename(target, new_name, owner)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            names: Option<&[String]>,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TrashedItem>, AppError> {
            self.inner
                .delete_items(paths, names, owner, progress, cancel)
        }
        fn copy_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            panic!("the job layer must call copy_items_partial (#1720 / #1854)");
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            names: Option<&[String]>,
            dest_names: Option<&[Option<String>]>,
            dest: &Path,
            owner: Option<isize>,
            conflict: &mut ConflictResolver,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<TransferDest>, AppError> {
            self.inner.move_items(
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
            self.inner
                .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
        }
    }

    /// Runs one transfer that reproduced two containers (parent `200` -> child `201`) and returns
    /// the record of write-backs.
    fn run_copy(preserve: bool) -> Vec<(PathBuf, Option<SystemTime>)> {
        let fs = Arc::new(ReproducingFs {
            inner: Arc::new(MockFileSystem::new(vec![])),
            reproduced: vec![
                (PathBuf::from("200"), fixed_time(300)),
                (PathBuf::from("201"), fixed_time(200)),
            ],
            stamps: Mutex::new(Vec::new()),
        });

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = JobManager::new(notifier.clone());
        // Pass the **same `Arc`** as source and destination to drop into the native route
        // (`use_native_transfer`).
        let any_fs: Arc<dyn FileSystem> = fs.clone();
        let items = TransferSource::all_from(
            vec![PathBuf::from("gdrive://10")],
            Vec::new(),
            &any_fs.clone(),
        );
        service.request_copy_items(
            items,
            PathBuf::from("gdrive://PARENT"),
            any_fs,
            None,
            crate::application::job_manager::TransferBehavior {
                preserve_dir_timestamps: preserve,
                ..Default::default()
            },
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);

        let stamps = fs.stamps.lock().unwrap();
        stamps.clone()
    }

    /// When the setting is chosen, it writes back to the containers the FS reported **from the
    /// deeper ones first**.
    ///
    /// The order is measured to pin that the reverse-order application (`apply_modified`) is in
    /// effect on both the parent and the child route — fixing the parent first and the child
    /// afterwards does not move the parent's time, but since the rule is expressed "by the order
    /// alone", it is set up so that a broken order is noticed.
    #[test]
    fn the_setting_writes_back_the_folders_the_destination_reproduced() {
        let stamps = run_copy(true);
        assert_eq!(
            stamps,
            vec![
                (PathBuf::from("201"), Some(fixed_time(200))),
                (PathBuf::from("200"), Some(fixed_time(300))),
            ],
            "should write back to the reproduced containers from the deeper one first; got: {stamps:?}"
        );
    }

    /// **If the setting is not chosen, nothing at all is written.**
    ///
    /// The FS side does not know the setting and returns the values obtainable with zero round
    /// trips unconditionally. If this stops being the gate, folder modification times would be
    /// written back on Google Drive alone, regardless of the setting.
    #[test]
    fn the_destination_report_alone_does_not_write_anything_back() {
        let stamps = run_copy(false);
        assert!(
            stamps.is_empty(),
            "should not write back with the setting OFF; got: {stamps:?}"
        );
    }
}
