//! A name taken from the source FS never leaves the destination folder (#3211).
//!
//! The names of the items being carried are data from the source — an archive entry
//! (`x/../../escaped.txt`), a name on Google Drive (`..\..\evil.bat`), a name on an SFTP server
//! (`C:evil.txt`). Joined as is, they land outside the destination (zip slip). These tests drive
//! `cross_fs_copy_items` — the merge point of Copy / Move / folder sync — into a **real local
//! folder** and look at the disk, so a name that slipped through shows up as a file outside the
//! destination rather than as a recorded call.

use super::super::{
    CopyJob, FileJob, ItemOutcomeKind, JobContext, MoveJob, TransferSource, cross_fs_copy_items,
};
use crate::domain::FileType;
use crate::domain::file_system::{
    FileItem, FileSystem, SubtreeFilter, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

type CopyRun = (
    Vec<super::super::ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
);

fn copy(
    src_fs: Arc<dyn FileSystem>,
    srcs: &[&str],
    dest_dir: &Path,
    dest_fs: Arc<dyn FileSystem>,
) -> CopyRun {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    cross_fs_copy_items(
        srcs.iter().map(PathBuf::from).collect(),
        None,
        None,
        src_fs,
        dest_dir.to_path_buf(),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    )
}

/// Every file under `root`, relative to it, sorted.
fn files_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// The names of the `Failed` rows, sorted.
fn failed_names(unfinished: &[UnfinishedItem]) -> Vec<String> {
    let mut names: Vec<String> = unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .map(|u| u.name.clone())
        .collect();
    names.sort();
    names
}

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, content) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap();
}

/// The reproduction of #3201: `x/../../escaped.txt` landed two levels above the destination, and
/// `y/C:probe.txt` was opened relative to the current directory of drive C.
#[test]
fn archive_entries_with_dot_dot_or_drive_names_stay_inside_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("a");
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let zip = tmp.path().join("evil.zip");
    make_zip(
        &zip,
        &[
            ("x/ok.txt", b"ok"),
            ("x/../../escaped.txt", b"escaped"),
            ("y/C:probe3211_drive.txt", b"drive"),
        ],
    );
    let src_fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
        zip.clone(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    ));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

    let (outcomes, unfinished, result) = copy(src_fs, &["x", "y"], &out, dest_fs);

    result.expect("a rejected name does not stop the transfer");
    assert_eq!(
        files_under(tmp.path()),
        vec!["a\\out\\x\\ok.txt".to_string(), "evil.zip".to_string()],
        "nothing may be written outside the destination"
    );
    let cwd_probe = std::env::current_dir().unwrap().join("probe3211_drive.txt");
    assert!(
        !cwd_probe.exists(),
        "the `C:` entry must not be written relative to the current directory"
    );
    // The `..` the provider keeps in the entry name shows up as a folder named `..` under `x`, and
    // the `C:` entry as a file under `y` — both are listed with the reason.
    assert_eq!(
        failed_names(&unfinished),
        vec!["..".to_string(), "C:probe3211_drive.txt".to_string()]
    );
    // Neither top-level folder was carried in full, so a Move keeps both sources.
    for outcome in &outcomes {
        assert!(
            matches!(outcome.kind, ItemOutcomeKind::CopiedPartial { .. }),
            "{:?} must not be a complete copy: {:?}",
            outcome.src,
            outcome.kind
        );
    }
}

/// A mock remote source (SFTP / Google Drive) whose names would climb out of the destination.
///
/// `/src/d` holds one ordinary file and four hostile names, one of them a folder named `..` with a
/// child, and `/src/t` is a top-level file named `..\evil5.txt`.
fn hostile_remote() -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec!["/src/d", "/src/t"]));
    src.mark_as_dir(PathBuf::from("/src/d"));
    src.mark_as_dir(PathBuf::from("/src/d/n4"));
    let file = |path: &str, name: &str| {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            4,
            None,
            0,
        )
    };
    src.set_directory_listing(
        PathBuf::from("/src/d"),
        vec![
            file("/src/d/ok", "ok.txt"),
            file("/src/d/n1", "..\\..\\evil1.txt"),
            file("/src/d/n2", "C:evil2_3211.txt"),
            file("/src/d/n3", "a/../../evil3.txt"),
            FileItem::new(
                "..".to_string(),
                PathBuf::from("/src/d/n4"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ],
    );
    src.set_directory_listing(
        PathBuf::from("/src/d/n4"),
        vec![file("/src/d/n4/x", "evil4.txt")],
    );
    for (path, name) in [
        ("/src/d/ok", "ok.txt"),
        ("/src/d/n1", "..\\..\\evil1.txt"),
        ("/src/d/n2", "C:evil2_3211.txt"),
        ("/src/d/n3", "a/../../evil3.txt"),
        ("/src/d/n4", ".."),
        ("/src/d/n4/x", "evil4.txt"),
        ("/src/t", "..\\evil5.txt"),
    ] {
        src.set_item_name(PathBuf::from(path), name);
        src.set_read_data(PathBuf::from(path), b"data".to_vec());
    }
    src.set_item_name(PathBuf::from("/src/d"), "d");
    src
}

#[test]
fn remote_names_with_separators_or_drives_are_rejected_for_a_local_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("a").join("out");
    std::fs::create_dir_all(&out).unwrap();
    let src = hostile_remote();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

    let (outcomes, unfinished, result) = copy(src, &["/src/d", "/src/t"], &out, dest_fs);

    result.expect("a rejected name does not stop the transfer");
    assert_eq!(
        files_under(tmp.path()),
        vec!["a\\out\\d\\ok.txt".to_string()],
        "nothing may be written outside the destination"
    );
    assert!(
        !std::env::current_dir()
            .unwrap()
            .join("evil2_3211.txt")
            .exists()
    );
    assert_eq!(
        failed_names(&unfinished),
        vec![
            "..".to_string(),
            "..\\..\\evil1.txt".to_string(),
            "..\\evil5.txt".to_string(),
            "C:evil2_3211.txt".to_string(),
            "a/../../evil3.txt".to_string(),
        ]
    );
    assert!(matches!(
        outcomes[0].kind,
        ItemOutcomeKind::CopiedPartial { .. }
    ));
    assert!(
        matches!(
            outcomes[1].kind,
            ItemOutcomeKind::Failed { wrote: false, .. }
        ),
        "a rejected top-level item is not carried: {:?}",
        outcomes[1].kind
    );
}

/// A Move keeps the source folder when a child's name was rejected — the child was never carried,
/// so deleting the folder would lose it.
#[test]
fn move_keeps_the_source_when_a_child_name_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let src = hostile_remote();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: vec![TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from("/src/d"),
            name: "d".to_string(),
            fs: src_fs,
            rel_dir: Vec::new(),
        }],
        dest: out.clone(),
        dest_fs: Arc::new(LocalFileSystem::new()),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let _ = job.execute(&ctx);

    assert!(out.join("d").join("ok.txt").exists());
    let deleted: Vec<PathBuf> = src
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) | CallLog::DeleteItemsPermanently(paths) => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(
        !deleted.contains(&PathBuf::from("/src/d")),
        "the source folder must not be deleted: {deleted:?}"
    );
}

/// An id-based destination (Google Drive / Box) takes the name as data, so a real name with a slash
/// (`2024/Q1`) still travels between two Drive accounts (#1855).
#[test]
fn id_based_destination_keeps_names_with_a_slash() {
    let src = Arc::new(MockFileSystem::new(vec!["/src/q"]));
    src.set_item_name(PathBuf::from("/src/q"), "2024/Q1");
    src.set_read_data(PathBuf::from("/src/q"), b"data".to_vec());
    let dest =
        Arc::new(MockFileSystem::new(vec![]).with_flat_id_children("gdrive://PARENT", vec![]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let (_outcomes, unfinished, result) =
        copy(src, &["/src/q"], Path::new("gdrive://PARENT"), dest_fs);

    result.expect("the copy succeeds");
    assert_eq!(failed_names(&unfinished), Vec::<String>::new());
    assert!(
        dest.get_calls().iter().any(|c| matches!(
            c,
            CallLog::CreateFile(parent, name) if parent == Path::new("gdrive://PARENT") && name == "2024/Q1"
        )),
        "the name is handed to the destination as is: {:?}",
        dest.get_calls()
    );
}

/// A path-based destination that is not a Windows path (SFTP / WebDAV / S3) keeps `:` in a name.
#[test]
fn remote_path_destination_keeps_names_with_a_colon() {
    let src = Arc::new(MockFileSystem::new(vec!["/src/log"]));
    src.set_item_name(PathBuf::from("/src/log"), "12:30.log");
    src.set_read_data(PathBuf::from("/src/log"), b"data".to_vec());
    let dest = Arc::new(MockFileSystem::new(vec!["/srv/dest"]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let (_outcomes, unfinished, result) = copy(src, &["/src/log"], Path::new("/srv/dest"), dest_fs);

    result.expect("the copy succeeds");
    assert_eq!(failed_names(&unfinished), Vec::<String>::new());
    assert_eq!(
        dest.get_write_data(Path::new("/srv/dest/12:30.log")),
        Some(b"data".to_vec())
    );
}

/// Runs a `CopyJob` of the folder `x` of `zip` into `out` with the narrowing `filter` (a held
/// filter / conditional copy, or an exclusion), and returns the rows of the transfer report.
fn copy_narrowed(zip: &Path, out: &Path, filter: SubtreeFilter) -> Vec<UnfinishedItem> {
    let src_fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
        zip.to_path_buf(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    ));
    run_narrowed_copy(&src_fs, "x", filter, out, Arc::new(LocalFileSystem::new()))
}

/// Runs a `CopyJob` of the folder `src` (named after its last segment) of `src_fs` into `dest` on
/// `dest_fs` with the narrowing `filter`, and returns the rows of the transfer report.
fn run_narrowed_copy(
    src_fs: &Arc<dyn FileSystem>,
    src: &str,
    filter: SubtreeFilter,
    dest: &Path,
    dest_fs: Arc<dyn FileSystem>,
) -> Vec<UnfinishedItem> {
    let name = src.rsplit('/').next().unwrap_or(src).to_string();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: vec![
            TransferSource::all_from(vec![PathBuf::from(src)], vec![name], src_fs)
                .remove(0)
                .with_subtree(Some(filter)),
        ],
        dest: dest.to_path_buf(),
        dest_fs,
        hwnd: None,
        verify: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let _ = job.execute(&ctx);
    ctx.transfer_report
        .into_inner()
        .map(|report| report.unfinished)
        .unwrap_or_default()
}

/// A narrowed copy (held filter / conditional copy #1451, exclusion #1406) puts the **folder names**
/// of the source into the subfolders it creates under the destination, so a folder named `..` in an
/// archive (`x/../../sub/a.txt`) would create `sub` — and write `a.txt` — outside the destination.
#[test]
fn narrowed_copy_does_not_create_folders_outside_the_destination() {
    for filter in [
        SubtreeFilter::Include("*.txt".to_string()),
        SubtreeFilter::Exclude(
            crate::domain::exclude_patterns::ExcludePatterns::parse("*.tmp")
                .unwrap()
                .unwrap(),
        ),
    ] {
        let label = format!("{filter:?}");
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("a").join("out");
        std::fs::create_dir_all(&out).unwrap();
        let zip = tmp.path().join("evil.zip");
        make_zip(
            &zip,
            &[
                ("x/ok.txt", b"ok"),
                ("x/skip.tmp", b"tmp"),
                ("x/../../sub3211/a.txt", b"escaped"),
            ],
        );

        let rows = copy_narrowed(&zip, &out, filter);

        assert_eq!(
            files_under(tmp.path()),
            vec!["a\\out\\x\\ok.txt".to_string(), "evil.zip".to_string()],
            "{label}: nothing may be written outside the destination"
        );
        assert!(
            !tmp.path().join("a").join("sub3211").exists() && !tmp.path().join("sub3211").exists(),
            "{label}: no folder may be created outside the destination"
        );
        assert_eq!(
            failed_names(&rows),
            vec!["..".to_string()],
            "{label}: the `..` folder is listed"
        );
    }
}

/// A narrowed copy keeps the folder names the destination accepts (PR#3232 review P2): the rule of
/// the expansion is the destination's, the same as an ordinary copy. A folder `reports:2026` copied
/// to an SFTP-like path destination, and `2024/Q1` to an id-based one (Google Drive), are descended
/// into and their matching files carried.
#[test]
fn narrowed_copy_keeps_folder_names_the_destination_accepts() {
    for (folder, dest_dir, id_based) in [
        ("reports:2026", "/srv/dest", false),
        ("2024/Q1", "gdrive://PARENT", true),
    ] {
        let src = Arc::new(MockFileSystem::new(vec!["/src/x"]));
        src.mark_as_dir(PathBuf::from("/src/x"));
        src.mark_as_dir(PathBuf::from("/src/x/r"));
        src.set_item_name(PathBuf::from("/src/x"), "x");
        src.set_item_name(PathBuf::from("/src/x/r"), folder);
        src.set_item_name(PathBuf::from("/src/x/r/a"), "a.txt");
        src.set_read_data(PathBuf::from("/src/x/r/a"), b"data".to_vec());
        src.set_directory_listing(
            PathBuf::from("/src/x"),
            vec![FileItem::new(
                folder.to_string(),
                PathBuf::from("/src/x/r"),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        src.set_directory_listing(
            PathBuf::from("/src/x/r"),
            vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("/src/x/r/a"),
                FileType::File,
                4,
                None,
                0,
            )],
        );
        let src_fs: Arc<dyn FileSystem> = src;
        let dest = if id_based {
            Arc::new(MockFileSystem::new(vec![]).with_flat_id_children(dest_dir, vec![]))
        } else {
            Arc::new(MockFileSystem::new(vec![dest_dir]))
        };
        let dest_fs: Arc<dyn FileSystem> = dest.clone();

        let rows = run_narrowed_copy(
            &src_fs,
            "/src/x",
            SubtreeFilter::Include("*.txt".to_string()),
            Path::new(dest_dir),
            dest_fs,
        );

        assert_eq!(
            failed_names(&rows),
            Vec::<String>::new(),
            "{folder:?}: nothing is rejected"
        );
        assert!(
            dest.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::CreateDir(_, name) if name == folder)),
            "{folder:?}: the folder is created at the destination: {:?}",
            dest.get_calls()
        );
    }
}
