//! Items of one job that would land on the same name, on the routes other than one call of the local
//! FS (#3404; that one is `local_filesystem::same_name_tests`).
//!
//! The results are read back from real folders, because what has to hold is that no content is lost.

use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferReport, TransferUndoInfo};
use crate::domain::error::AppError;
use crate::domain::exclude_patterns::ExcludePatterns;
use crate::domain::file_system::{
    FileItem, FileSystem, ListingSink, NameEquivalence, ProgressInfo, SubtreeFilter, TransferDest,
    TransferSource, TrashedItem, UnfinishedKind, WritableFileSystem,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::UnattendedPolicy::{self, KeepBoth, KeepNewer, Overwrite, Skip};
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, JobUiDelegate, OverwriteChoice,
};
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::local_filesystem::query::set_case_sensitive;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const SETTLED: [UnattendedPolicy; 3] = [Overwrite, Skip, KeepNewer];

/// Real folders behind the behavior of a cloud: no confirmation and no settling of its own.
///
/// `native`: transfers within one instance are done by itself, item after item, as the server-side
/// transfers do. Otherwise everything is streamed.
struct CloudLike {
    disk: LocalFileSystem,
    native: bool,
    /// The name rule it declares. The folders behind it follow their own.
    rule: NameEquivalence,
    /// The paths that were asked for with `get_item` or listed.
    reads: Mutex<Vec<PathBuf>>,
    /// Whether it can remove an empty folder, which Google Drive and WebDAV cannot.
    removes_empty_dirs: bool,
    /// Whether an overwrite with a folder on either side is refused item by item, as on Dropbox, Box,
    /// Google Drive, pCloud and WebDAV (#3423). Otherwise it ends the transfer.
    refuses_folders: bool,
}

impl CloudLike {
    fn new(native: bool) -> Arc<Self> {
        Self::with_rule(native, NameEquivalence::IgnoreCase)
    }

    fn with_rule(native: bool, rule: NameEquivalence) -> Arc<Self> {
        Arc::new(Self {
            disk: LocalFileSystem::new(),
            native,
            rule,
            reads: Mutex::default(),
            removes_empty_dirs: true,
            refuses_folders: false,
        })
    }

    fn transfer(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut ConflictResolver,
        is_move: bool,
    ) -> Result<(), AppError> {
        for (at, src) in srcs.iter().enumerate() {
            let name = dest_names
                .and_then(|n| n[at].clone())
                .or_else(|| names.map(|n| n[at].clone()))
                .expect("a name");
            let mut target = dest.join(&name);
            if target.exists() {
                match conflict.resolve(&ConflictInfo::named(&name)) {
                    ConflictResolution::Skip => continue,
                    ConflictResolution::Overwrite
                        if self.refuses_folders && (src.is_dir() || target.is_dir()) =>
                    {
                        conflict.refuse_overwrite(src, &name, src.is_dir(), target.is_dir());
                        continue;
                    }
                    ConflictResolution::Overwrite if target.is_dir() => {
                        return Err(AppError::Io(std::io::ErrorKind::Unsupported.into()));
                    }
                    ConflictResolution::Overwrite => std::fs::remove_file(&target)?,
                    ConflictResolution::KeepBoth => {
                        let free =
                            crate::application::unique_name::resolve_duplicate_name(&name, |n| {
                                dest.join(n).exists()
                            });
                        target = dest.join(free);
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
            if is_move {
                std::fs::rename(src, &target)?;
            } else if src.is_dir() {
                copy_tree(src, &target)?;
            } else {
                std::fs::copy(src, &target)?;
            }
        }
        Ok(())
    }
}

fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

impl FileSystem for CloudLike {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.reads.lock().unwrap().push(path.to_path_buf());
        self.disk.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.reads.lock().unwrap().push(path.to_path_buf());
        self.disk.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.disk.open_read(path)
    }
    fn name_equivalence(&self) -> NameEquivalence {
        self.rule
    }
    fn aliases_same_entry(&self, a: &Path, b: &Path) -> Result<bool, AppError> {
        let id = |path: &Path| std::fs::canonicalize(path);
        Ok(id(a)? == id(b)?)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for CloudLike {
    fn supports_native_transfer(&self) -> bool {
        self.native
    }
    fn create_dir_impl(
        &self,
        parent: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let path = join_child(parent, name);
        std::fs::create_dir(&path)?;
        Ok(path)
    }
    fn create_file(
        &self,
        parent: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.disk.create_file(parent, name, owner)
    }
    fn rename(&self, _: &Path, _: &str, _: Option<isize>) -> Result<(), AppError> {
        unreachable!("no transfer here renames")
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        for path in paths {
            if path.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        Ok(Vec::new())
    }
    fn removes_empty_dirs(&self) -> bool {
        self.removes_empty_dirs
    }
    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        if !self.removes_empty_dirs {
            return Ok(crate::domain::file_system::EmptyDirRemoval::Unsupported);
        }
        self.disk
            .as_writable()
            .expect("writable")
            .remove_empty_dir(path)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.transfer(srcs, names, dest_names, dest, conflict, false)
            .map(|()| Vec::new())
    }
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.transfer(srcs, names, dest_names, dest, conflict, true)
            .map(|()| Vec::new())
    }
    fn duplicate_item(
        &self,
        _: &Path,
        _: &Path,
        _: &str,
        _: Option<isize>,
        _: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        unreachable!("no transfer here duplicates")
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.disk
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        self.disk
            .as_writable()
            .expect("writable")
            .timestamp_change_support()
    }
    fn set_attributes(&self, _: &Path, _: u32) -> Result<(), AppError> {
        Ok(())
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.disk.open_write(path, size_hint, progress, cancel)
    }
}

/// Which route carries the items.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    /// Two instances.
    Streaming,
    /// One instance that transfers by itself.
    ServerSide,
}

const ROUTES: [Route; 2] = [Route::Streaming, Route::ServerSide];

fn ago(days: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 - days * 24 * 60 * 60)
}

/// The answers of the confirmation, in order, and how many were asked for.
struct Answers(Mutex<Vec<OverwriteChoice>>);

impl JobUiDelegate for Answers {
    fn ask_overwrite(&self, conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        let mut answers = self.0.lock().unwrap();
        assert!(!answers.is_empty(), "not expected: {}", conflict.name);
        answers.remove(0)
    }
}

struct Ran {
    result: Result<(), AppError>,
    report: TransferReport,
    undo: TransferUndoInfo,
}

impl Ran {
    /// The rows as `parent\name`, all of which must say that another item has the name.
    fn left(&self) -> Vec<String> {
        self.result.as_ref().expect("the transfer succeeds");
        let mut left = Vec::new();
        for row in &self.report.unfinished {
            assert!(
                matches!(row.kind, UnfinishedKind::SameNameInTransfer),
                "{row:?}"
            );
            assert!(
                self.report.sources.iter().any(|s| s.path == row.top_src),
                "a retry finds the owner of {row:?}"
            );
            let parent = row.src.parent().and_then(Path::file_name).unwrap();
            left.push(format!("{}\\{}", parent.display(), row.name));
        }
        left
    }

    /// Every row as `(parent\name, kind)`, each of which a retry finds the owner of.
    fn rows(&self) -> Vec<(String, UnfinishedKind)> {
        self.result.as_ref().expect("the transfer succeeds");
        let mut rows = Vec::new();
        for row in &self.report.unfinished {
            assert!(
                self.report.sources.iter().any(|s| s.path == row.top_src),
                "a retry finds the owner of {row:?}"
            );
            let parent = row.src.parent().and_then(Path::file_name).unwrap();
            rows.push((
                format!("{}\\{}", parent.display(), row.name),
                row.kind.clone(),
            ));
        }
        rows
    }
}

/// A temp dir holding an empty destination `d`. `put` creates the sources next to it.
struct Fixture {
    root: tempfile::TempDir,
    _com: ComScope,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir(root.path().join("d")).expect("destination");
        Self {
            root,
            _com: ComScope::new(),
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel.replace('/', "\\"))
    }

    /// Creates a file modified `days` days before a fixed time.
    fn put(&self, rel: &str, text: &str, days: u64) -> PathBuf {
        let path = self.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
        std::fs::write(&path, text).expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(ago(days)))
            .expect("set the time");
        path
    }

    /// `path=content` of every file and `path\` of every empty folder below `rel`, sorted.
    fn tree(&self, rel: &str) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read_dir") {
                let path = entry.expect("entry").path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if !path.is_dir() {
                    let text = std::fs::read_to_string(&path).unwrap();
                    found.push(format!("{name}={text}"));
                } else if std::fs::read_dir(&path).unwrap().next().is_none() {
                    found.push(format!("{name}\\"));
                } else {
                    walk(root, &path, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.at(rel), &self.at(rel), &mut found);
        found.sort();
        found
    }

    fn sources(&self, fs: &Arc<dyn FileSystem>, rels: &[&str]) -> Vec<TransferSource> {
        let paths: Vec<PathBuf> = rels.iter().map(|rel| self.at(rel)).collect();
        let names = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        TransferSource::all_from(paths, names, fs)
    }

    fn run_route(
        &self,
        route: Route,
        is_move: bool,
        policy: impl Into<Option<UnattendedPolicy>>,
        answers: &[OverwriteChoice],
        rels: &[&str],
    ) -> Ran {
        let src: Arc<dyn FileSystem> = CloudLike::new(route == Route::ServerSide);
        let dest = match route {
            Route::Streaming => CloudLike::new(false) as Arc<dyn FileSystem>,
            Route::ServerSide => src.clone(),
        };
        let items = self.sources(&src, rels);
        self.run(is_move, policy.into(), answers, items, dest)
    }

    /// Runs one job to `d` and checks that every answer was asked for.
    fn run(
        &self,
        is_move: bool,
        unattended: Option<UnattendedPolicy>,
        answers: &[OverwriteChoice],
        items: Vec<TransferSource>,
        dest_fs: Arc<dyn FileSystem>,
    ) -> Ran {
        let ui = Answers(Mutex::new(answers.to_vec()));
        let cancel = AtomicBool::new(false);
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &|_: ProgressInfo| {},
            cancellation_token: &cancel,
            ui: &ui,
            archive_password: None,
            transfer_undo: Default::default(),
            transfer_report: Default::default(),
        };
        let dest = self.at("d");
        let result = if is_move {
            MoveJob {
                probe_sources: Vec::new(),
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: true,
                unattended,
                timestamp_tolerance: Default::default(),
                verify: false,
            }
            .execute(&ctx)
        } else {
            CopyJob {
                probe_sources: Vec::new(),
                items,
                dest,
                dest_fs,
                hwnd: None,
                acl: Default::default(),
                preserve_dir_timestamps: true,
                unattended,
                timestamp_tolerance: Default::default(),
                verify: false,
            }
            .execute(&ctx)
        };
        assert!(ui.0.lock().unwrap().is_empty(), "an answer was not needed");
        Ran {
            result,
            report: ctx.transfer_report.take().expect("a report"),
            undo: ctx.transfer_undo.take().expect("an Undo record"),
        }
    }
}

/// Fails when: the later file overwrites the earlier one, or a move then removes the source of one
/// that did not arrive.
#[test]
fn one_file_is_carried_and_the_others_stay() {
    for route in ROUTES {
        for is_move in [false, true] {
            for policy in SETTLED {
                let f = Fixture::new();
                f.put("x/a.txt", "x", 3);
                f.put("y/A.txt", "y", 1);
                f.put("z/a.txt", "z", 2);
                f.put("z/other.txt", "other", 2);
                let case = format!("{route:?} move={is_move} {policy:?}");

                let ran = f.run_route(
                    route,
                    is_move,
                    policy,
                    &[],
                    &["x/a.txt", "y/A.txt", "z/a.txt", "z/other.txt"],
                );

                let newest = policy == KeepNewer;
                let (carried, left) = if newest {
                    ("A.txt=y", ["x\\a.txt", "z\\a.txt"])
                } else {
                    ("a.txt=x", ["y\\A.txt", "z\\a.txt"])
                };
                assert_eq!(f.tree("d"), [carried, "other.txt=other"], "{case}");
                assert_eq!(ran.left(), left, "{case}");
                assert!(!ran.undo.clean, "{case}");
                for rel in ["x/a.txt", "y/A.txt", "z/a.txt"] {
                    let was_carried = (rel == "y/A.txt") == newest && rel != "z/a.txt";
                    assert_eq!(
                        f.at(rel).exists(),
                        !(is_move && was_carried),
                        "{case} {rel}"
                    );
                }
            }
        }
    }
}

/// An item that already is at the destination is not one of the transfer's, so the policy applies to
/// the one that is carried.
#[test]
fn what_was_there_before_follows_the_policy() {
    for route in ROUTES {
        for (policy, expected) in [(Overwrite, "x"), (Skip, "old"), (KeepNewer, "y")] {
            let f = Fixture::new();
            f.put("d/a.txt", "old", 2);
            f.put("x/a.txt", "x", 3);
            f.put("y/a.txt", "y", 1);

            // The stand-in for the server side does not compare times.
            if route == Route::ServerSide && policy == KeepNewer {
                continue;
            }
            f.run_route(route, false, policy, &[], &["x/a.txt", "y/a.txt"]);

            assert_eq!(
                f.tree("d"),
                [format!("a.txt={expected}")],
                "{route:?} {policy:?}"
            );
        }
    }
}

/// Folders of the same name are merged with everything in them, and the rule applies to the files.
///
/// Fails when: a whole folder is left out or refused, an empty folder is lost, or a move leaves the
/// emptied folders behind.
#[test]
fn folders_are_merged() {
    for route in ROUTES {
        for is_move in [false, true] {
            let f = Fixture::new();
            f.put("x/dir/a.txt", "x", 3);
            f.put("x/dir/sub/only-x.txt", "1", 3);
            f.put("y/dir/a.txt", "y", 1);
            f.put("y/dir/sub/only-y.txt", "2", 3);
            std::fs::create_dir(f.at("y/dir/empty")).unwrap();
            let case = format!("{route:?} move={is_move}");

            let ran = f.run_route(route, is_move, Overwrite, &[], &["x/dir", "y/dir"]);

            assert_eq!(
                f.tree("d"),
                [
                    "dir\\a.txt=x",
                    "dir\\empty\\",
                    "dir\\sub\\only-x.txt=1",
                    "dir\\sub\\only-y.txt=2"
                ],
                "{case}"
            );
            assert_eq!(ran.left(), ["dir\\a.txt"], "{case}");
            assert!(!ran.undo.clean && ran.undo.overwrote, "{case}");
            if is_move {
                assert!(!f.at("x/dir").exists(), "{case}");
                assert_eq!(f.tree("y"), ["dir\\a.txt=y"], "{case}");
            }
        }
    }
}

/// Two empty folders still make one at the destination, with the time of the first.
#[test]
fn empty_folders_are_merged_and_keep_the_time() {
    for route in ROUTES {
        for is_move in [false, true] {
            let f = Fixture::new();
            for (rel, days) in [("x/dir", 5), ("y/dir", 1)] {
                std::fs::create_dir_all(f.at(rel)).unwrap();
                LocalFileSystem::new()
                    .update_timestamps(&f.at(rel), None, Some(ago(days)), None, None)
                    .unwrap();
            }

            let ran = f.run_route(route, is_move, Skip, &[], &["x/dir", "y/dir"]);

            assert_eq!(ran.left(), [""; 0]);
            assert_eq!(f.tree("d"), ["dir\\"]);
            let modified = std::fs::metadata(f.at("d/dir")).unwrap().modified();
            assert_eq!(modified.unwrap(), ago(5), "{route:?} move={is_move}");
            assert_eq!(f.at("x/dir").exists(), !is_move);
            assert_eq!(f.at("y/dir").exists(), !is_move);
        }
    }
}

/// A server-side transfer refuses a folder that is at the destination already, so nothing is merged
/// into it. Streaming adds to it as it does for one folder.
#[test]
fn an_existing_folder_is_added_to_only_where_one_folder_would_be() {
    for route in ROUTES {
        let f = Fixture::new();
        f.put("d/dir/old.txt", "old", 9);
        f.put("x/dir/a.txt", "x", 3);
        f.put("y/dir/b.txt", "y", 1);

        let ran = f.run_route(route, true, Overwrite, &[], &["x/dir", "y/dir"]);

        if route == Route::Streaming {
            assert_eq!(ran.left(), [""; 0]);
            assert_eq!(
                f.tree("d"),
                ["dir\\a.txt=x", "dir\\b.txt=y", "dir\\old.txt=old"]
            );
        } else {
            assert!(ran.result.is_err(), "refused as for one folder");
            assert_eq!(f.tree("d"), ["dir\\old.txt=old"]);
            assert_eq!(f.tree("x"), ["dir\\a.txt=x"]);
            assert_eq!(f.tree("y"), ["dir\\b.txt=y"]);
            assert!(
                ran.report
                    .unfinished
                    .iter()
                    .any(|row| matches!(row.kind, UnfinishedKind::SameNameInTransfer)
                        && row.src == f.at("y/dir"))
            );
        }
    }
}

/// A file and a folder: the first one decides unless something is at the destination.
#[test]
fn a_file_and_a_folder_do_not_mix() {
    for route in ROUTES {
        for (order, expected) in [(["x/n", "y/n"], "n=file"), (["y/n", "x/n"], "n\\in.txt=in")] {
            let f = Fixture::new();
            f.put("x/n", "file", 1);
            f.put("y/n/in.txt", "in", 2);

            let ran = f.run_route(route, true, Overwrite, &[], &order);

            assert_eq!(f.tree("d"), [expected], "{route:?} {order:?}");
            assert_eq!(ran.left().len(), 1);
            assert!(f.at(order[1]).exists());
        }
    }
}

fn excluding(source: TransferSource) -> TransferSource {
    let patterns = ExcludePatterns::parse("*.tmp").unwrap().unwrap();
    source.with_subtree(Some(SubtreeFilter::Exclude(patterns)))
}

/// Exclude patterns take apart only the folder that has something to exclude. The other one reaches
/// the shell in another call (measured in #3388: its file overwrote the first one).
///
/// Fails when: the local FS is trusted to settle what it gets in several calls.
#[test]
fn local_transfers_with_exclude_patterns_are_settled() {
    for is_move in [false, true] {
        for policy in SETTLED {
            for order in [["x/box", "y/box"], ["y/box", "x/box"]] {
                let f = Fixture::new();
                f.put("x/box/a.txt", "x", 3);
                f.put("x/box/junk.tmp", "junk", 3);
                f.put("y/box/a.txt", "y", 1);
                f.put("y/box/more.txt", "more", 1);
                let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
                let items = f.sources(&fs, &order).into_iter().map(excluding).collect();
                let case = format!("move={is_move} {policy:?} {order:?}");

                let ran = f.run(is_move, Some(policy), &[], items, fs);

                let wins = if policy == KeepNewer || order[0] == "y/box" {
                    "y"
                } else {
                    "x"
                };
                assert_eq!(
                    f.tree("d"),
                    [format!("box\\a.txt={wins}"), "box\\more.txt=more".into()],
                    "{case}"
                );
                assert_eq!(ran.left(), ["box\\a.txt"], "{case}");
                let loser = if wins == "x" { "y" } else { "x" };
                assert!(f.at(&format!("{loser}/box/a.txt")).exists(), "{case}");
                assert!(f.at("x/box/junk.tmp").exists(), "{case}");
                assert_eq!(f.at(&format!("{wins}/box/a.txt")).exists(), !is_move);
            }
        }
    }
}

/// Items of two source file systems go in two groups.
#[test]
fn items_of_two_file_systems_are_settled_together() {
    for policy in SETTLED {
        let f = Fixture::new();
        f.put("x/a.txt", "x", 1);
        f.put("y/a.txt", "y", 2);
        let dest: Arc<dyn FileSystem> = CloudLike::new(true);
        let other: Arc<dyn FileSystem> = CloudLike::new(true);
        let mut items = f.sources(&dest, &["x/a.txt"]);
        items.extend(f.sources(&other, &["y/a.txt"]));

        let ran = f.run(true, Some(policy), &[], items, dest);

        assert_eq!(f.tree("d"), ["a.txt=x"]);
        assert_eq!(ran.left(), ["y\\a.txt"]);
        assert!(f.at("y/a.txt").exists());
    }
}

/// `a.txt` and `A.txt` of **one** folder meet only while it is streamed.
///
/// Fails when: the copy looks only at what is at the destination by then.
#[test]
fn names_in_one_folder_are_told_apart_while_streaming() {
    for policy in SETTLED {
        // Either one is newer, because the order within a folder is not the one of the listing.
        for (is_move, days) in [
            (false, [1, 2]),
            (false, [2, 1]),
            (true, [1, 2]),
            (true, [2, 1]),
        ] {
            let f = Fixture::new();
            std::fs::create_dir_all(f.at("x/dir")).unwrap();
            if !set_case_sensitive(&f.at("x/dir"), true) {
                eprintln!("skipped: cannot set the case-sensitive attribute here");
                return;
            }
            f.put("x/dir/a.txt", "lower", days[0]);
            f.put("x/dir/A.txt", "upper", days[1]);

            let ran = f.run_route(Route::Streaming, is_move, policy, &[], &["x/dir"]);

            let arrived = f.tree("d");
            assert_eq!(arrived.len(), 1, "{arrived:?}");
            let lower = arrived[0].ends_with("=lower");
            assert!(
                policy != KeepNewer || lower == (days[0] < days[1]),
                "the newer one: {arrived:?}"
            );
            assert_eq!(
                ran.left(),
                [if lower { "dir\\A.txt" } else { "dir\\a.txt" }]
            );
            assert_eq!(f.tree("x").len(), 2, "both stay at the source");
        }
    }
}

/// An item that already is in its place comes before the others, also when it comes later.
#[test]
fn an_item_in_its_place_is_not_overwritten() {
    for policy in SETTLED {
        let f = Fixture::new();
        f.put("x/a.txt", "x", 1);
        f.put("x/B.txt", "x", 1);
        f.put("d/a.txt", "here", 5);
        f.put("d/b.txt", "here", 5);
        let fs: Arc<dyn FileSystem> = CloudLike::new(false);
        let items = f.sources(&fs, &["x/a.txt", "d/a.txt", "x/B.txt", "d/b.txt"]);

        f.run(true, Some(policy), &[], items, fs);

        assert_eq!(f.tree("d"), ["a.txt=here", "b.txt=here"], "{policy:?}");
        assert_eq!(f.tree("x"), ["B.txt=x", "a.txt=x"], "{policy:?}");
    }
}

/// Fails when: a transfer in which no two names meet pays for a lookup.
#[test]
fn nothing_is_read_where_no_names_meet() {
    let f = Fixture::new();
    f.put("x/a.txt", "x", 1);
    f.put("y/b.txt", "y", 2);
    for policy in [None, Some(Overwrite), Some(KeepNewer)] {
        let fs = CloudLike::new(true);
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let items = f.sources(&dyn_fs, &["x/a.txt", "y/b.txt"]);

        let answers: &[OverwriteChoice] = &[];
        f.run(false, policy, answers, items, dyn_fs);

        // Once each, for the times of the folders (#1486).
        assert_eq!(
            *fs.reads.lock().unwrap(),
            [f.at("x/a.txt"), f.at("y/b.txt")],
            "{policy:?}"
        );
        std::fs::remove_dir_all(f.at("d")).unwrap();
        std::fs::create_dir(f.at("d")).unwrap();
    }
}

/// "Keep both" replaces nothing, so all of them arrive.
#[test]
fn keep_both_carries_all() {
    let f = Fixture::new();
    f.put("x/a.txt", "x", 1);
    f.put("y/a.txt", "y", 2);

    let ran = f.run_route(
        Route::Streaming,
        false,
        KeepBoth,
        &[],
        &["x/a.txt", "y/a.txt"],
    );

    assert_eq!(ran.left(), [""; 0]);
    assert_eq!(f.tree("d").len(), 2);
}

/// With the confirmation, "Overwrite all" is about what was at the destination. It was given for
/// `old.txt`, so the second `a.txt` stays.
///
/// Fails when: the answer is applied to an item of the same transfer.
#[test]
fn overwrite_all_does_not_cover_the_items_of_the_transfer() {
    for route in ROUTES {
        for is_move in [false, true] {
            let f = Fixture::new();
            f.put("d/old.txt", "before", 9);
            f.put("x/old.txt", "new", 1);
            f.put("x/a.txt", "x", 3);
            f.put("y/a.txt", "y", 1);
            f.put("y/b.txt", "b", 1);
            let case = format!("{route:?} move={is_move}");

            let ran = f.run_route(
                route,
                is_move,
                None,
                &[OverwriteChoice::OverwriteAll],
                &["x/old.txt", "x/a.txt", "y/a.txt", "y/b.txt"],
            );

            assert_eq!(f.tree("d"), ["a.txt=x", "b.txt=b", "old.txt=new"], "{case}");
            assert_eq!(ran.left(), ["y\\a.txt"], "{case}");
            assert!(f.at("y/a.txt").exists(), "{case}");
            assert!(!ran.undo.clean, "{case}");
        }
    }
}

/// An answer given for the collision itself is carried out: one "Overwrite", and "Overwrite all" for
/// the item it was asked about. From the next one on, the items stay.
#[test]
fn an_answer_about_the_collision_itself_is_carried_out() {
    for route in ROUTES {
        let f = Fixture::new();
        for (dir, days) in [("x", 4), ("y", 3), ("z", 2), ("w", 1)] {
            f.put(&format!("{dir}/a.txt"), dir, days);
        }

        let ran = f.run_route(
            route,
            false,
            None,
            &[OverwriteChoice::Overwrite, OverwriteChoice::OverwriteAll],
            &["x/a.txt", "y/a.txt", "z/a.txt", "w/a.txt"],
        );

        assert_eq!(f.tree("d"), ["a.txt=z"], "{route:?}");
        assert_eq!(ran.left(), ["w\\a.txt"], "{route:?}");
    }
}

/// An earlier item that was skipped did not land, so the later one meets the user's item and
/// "Overwrite all" covers it.
#[test]
fn a_skipped_item_does_not_protect_what_was_there() {
    for route in ROUTES {
        let f = Fixture::new();
        f.put("d/a.txt", "before", 9);
        f.put("d/b.txt", "before", 9);
        f.put("x/a.txt", "x", 3);
        f.put("x/b.txt", "x", 3);
        f.put("y/a.txt", "y", 1);

        f.run_route(
            route,
            false,
            None,
            &[OverwriteChoice::Skip, OverwriteChoice::OverwriteAll],
            &["x/a.txt", "x/b.txt", "y/a.txt"],
        );

        assert_eq!(f.tree("d"), ["a.txt=y", "b.txt=x"], "{route:?}");
    }
}

/// A streamed item sees what a server-side transfer of the same job placed before it.
#[test]
fn overwrite_all_holds_across_the_routes() {
    let f = Fixture::new();
    f.put("d/old.txt", "before", 9);
    f.put("x/old.txt", "new", 1);
    f.put("x/a.txt", "x", 3);
    f.put("y/a.txt", "y", 1);
    let dest: Arc<dyn FileSystem> = CloudLike::new(true);
    let other: Arc<dyn FileSystem> = CloudLike::new(true);
    let mut items = f.sources(&dest, &["x/old.txt", "x/a.txt"]);
    items.extend(f.sources(&other, &["y/a.txt"]));

    let ran = f.run(true, None, &[OverwriteChoice::OverwriteAll], items, dest);

    assert_eq!(f.tree("d"), ["a.txt=x", "old.txt=new"]);
    assert_eq!(ran.left(), ["y\\a.txt"]);
    assert!(f.at("y/a.txt").exists());
}

/// A link to a folder is not taken apart: a move would empty what it points at.
#[test]
fn a_link_to_a_folder_is_not_taken_apart() {
    let f = Fixture::new();
    f.put("target/keep.txt", "keep", 1);
    f.put("x/dir/a.txt", "x", 1);
    std::fs::create_dir(f.at("y")).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(f.at("y/dir"))
        .arg(f.at("target"))
        .output()
        .expect("mklink");
    assert!(made.status.success());

    let ran = f.run_route(Route::Streaming, true, Overwrite, &[], &["x/dir", "y/dir"]);

    assert_eq!(ran.left(), ["y\\dir"]);
    assert_eq!(f.tree("d"), ["dir\\a.txt=x"]);
    assert_eq!(f.tree("target"), ["keep.txt=keep"]);
}

/// The two file systems of a route whose server declares `rule`.
fn pair(route: Route, rule: NameEquivalence) -> (Arc<dyn FileSystem>, Arc<dyn FileSystem>) {
    let native = route == Route::ServerSide;
    let src: Arc<dyn FileSystem> = CloudLike::with_rule(native, rule);
    let dest = if native {
        src.clone()
    } else {
        CloudLike::with_rule(false, rule)
    };
    (src, dest)
}

/// `Dir` and `dir` are one folder at the destination, also if the server does not say so. With exclude
/// patterns they are taken apart and reach it in two groups.
///
/// Fails when: what the transfer placed is looked up by the spelling of the folder.
#[test]
fn a_folder_spelled_differently_hides_nothing() {
    for route in ROUTES {
        for rule in [NameEquivalence::IgnoreCase, NameEquivalence::Exact] {
            for policy in [None, Some(Overwrite)] {
                let f = Fixture::new();
                f.put("d/old.txt", "before", 9);
                f.put("x/old.txt", "new", 1);
                for (dir, text) in [("x/Dir", "x"), ("y/dir", "y")] {
                    f.put(&format!("{dir}/a.txt"), text, 1);
                    f.put(&format!("{dir}/junk.tmp"), "junk", 1);
                }
                let (src, dest) = pair(route, rule);
                let items = f
                    .sources(&src, &["x/old.txt", "x/Dir", "y/dir"])
                    .into_iter()
                    .map(excluding)
                    .collect();
                let answers: &[_] = match policy {
                    None => &[OverwriteChoice::OverwriteAll],
                    Some(_) => &[],
                };
                let case = format!("{route:?} {rule:?} {policy:?}");

                let ran = f.run(true, policy, answers, items, dest);

                assert_eq!(f.tree("d"), ["Dir\\a.txt=x", "old.txt=new"], "{case}");
                assert_eq!(ran.left(), ["dir\\a.txt"], "{case}");
                assert!(f.at("y/dir/a.txt").exists(), "{case}");
            }
        }
    }
}

/// A server on Windows ignores case although SFTP and WebDAV tell it apart.
///
/// Fails when: the declared rule alone decides.
#[test]
fn a_server_that_ignores_case_silently_is_asked() {
    for route in ROUTES {
        for policy in SETTLED {
            let f = Fixture::new();
            f.put("x/a.txt", "x", 1);
            f.put("y/A.txt", "y", 2);
            let (src, dest) = pair(route, NameEquivalence::Exact);
            let items = f.sources(&src, &["x/a.txt", "y/A.txt"]);

            let ran = f.run(true, Some(policy), &[], items, dest);

            assert_eq!(f.tree("d"), ["a.txt=x"], "{route:?} {policy:?}");
            assert_eq!(ran.left(), ["y\\A.txt"], "{route:?} {policy:?}");
            assert!(f.at("y/A.txt").exists());
        }
    }
}

/// Such a server also meets a folder that the transfer has merged: `x/dir` and `y/dir` become one
/// folder, and `z/Dir` is the same one although the server does not say so.
///
/// Fails when: a folder that the job creates by itself is not known as its own. `z/Dir` then replaces
/// it with what was carried into it (WebDAV; here the server refuses), or is left out unlisted.
#[test]
fn a_merged_folder_is_not_replaced_by_another_spelling() {
    for route in ROUTES {
        for policy in SETTLED {
            for is_move in [false, true] {
                for before in [false, true] {
                    let f = Fixture::new();
                    f.put("x/top.txt", "top", 1);
                    f.put("x/dir/1.txt", "x", 1);
                    f.put("y/dir/2.txt", "y", 1);
                    f.put("z/Dir/3.txt", "z", 1);
                    let (src, dest) = pair(route, NameEquivalence::Exact);
                    let mut rels = vec!["x/dir", "y/dir", "z/Dir"];
                    // The folder then comes after a group that is placed in the destination itself.
                    if before {
                        rels.insert(0, "x/top.txt");
                    }
                    let items = f.sources(&src, &rels);
                    let case = format!("{route:?} {policy:?} move={is_move} before={before}");

                    let ran = f.run(is_move, Some(policy), &[], items, dest);

                    let mut expected = vec!["dir\\1.txt=x", "dir\\2.txt=y"];
                    if route == Route::Streaming {
                        expected.push("dir\\3.txt=z");
                        assert_eq!(ran.left(), [""; 0], "{case}");
                    } else {
                        assert_eq!(ran.left(), ["z\\Dir"], "{case}");
                        assert!(f.at("z/Dir/3.txt").exists(), "{case}");
                    }
                    if before {
                        expected.push("top.txt=top");
                    }
                    assert_eq!(f.tree("d"), expected, "{case}");
                }
            }
        }
    }
}

/// The same with nothing in the first two folders, so that `z/Dir` is the only item to carry.
///
/// Fails when: the folders are looked at only if there are several items.
#[test]
fn a_merged_empty_folder_is_the_transfers_own() {
    for policy in SETTLED {
        let f = Fixture::new();
        std::fs::create_dir_all(f.at("x/dir")).expect("folder");
        std::fs::create_dir_all(f.at("y/dir")).expect("folder");
        f.put("z/Dir/3.txt", "z", 1);
        let (src, dest) = pair(Route::ServerSide, NameEquivalence::Exact);
        let items = f.sources(&src, &["x/dir", "y/dir", "z/Dir"]);

        let ran = f.run(false, Some(policy), &[], items, dest);

        assert_eq!(ran.left(), ["z\\Dir"], "{policy:?}");
        assert_eq!(f.tree("d"), ["dir\\"], "{policy:?}");
    }
}

/// Where the server does tell the names apart, both arrive.
///
/// Fails when: a name that is not there yet is taken for the one that is.
#[test]
fn a_server_that_tells_case_apart_gets_both() {
    for route in ROUTES {
        for policy in [None, Some(Overwrite)] {
            let f = Fixture::new();
            if !set_case_sensitive(&f.at("d"), true) {
                eprintln!("skipped: cannot set the case-sensitive attribute here");
                return;
            }
            f.put("x/a.txt", "x", 1);
            f.put("y/A.txt", "y", 2);
            f.put("x/dir/1.txt", "1", 1);
            f.put("y/Dir/1.txt", "2", 1);
            let (src, dest) = pair(route, NameEquivalence::Exact);
            let items = f.sources(&src, &["x/a.txt", "y/A.txt", "x/dir", "y/Dir"]);

            let ran = f.run(false, policy, &[], items, dest);

            assert_eq!(ran.left(), [""; 0], "{route:?} {policy:?}");
            assert_eq!(
                f.tree("d"),
                ["A.txt=y", "Dir\\1.txt=2", "a.txt=x", "dir\\1.txt=1"],
                "{route:?} {policy:?}"
            );
        }
    }
}

/// #3401: a job that opened a colliding folder hands over that the source folder tells names apart by
/// case, for the tags to follow. The move has removed that folder by then.
///
/// Fails when: the copy or the move does not take what the file system noted.
#[test]
fn an_opened_folder_that_tells_case_apart_is_in_the_undo_record() {
    for is_move in [false, true] {
        let f = Fixture::new();
        f.put("x/dir/a.txt", "x", 1);
        std::fs::remove_file(f.at("x/dir/a.txt")).expect("empty it");
        if !set_case_sensitive(&f.at("x/dir"), true) {
            eprintln!("skipped: cannot set the case-sensitive attribute here");
            return;
        }
        f.put("x/dir/a.txt", "x", 1);
        std::fs::create_dir_all(f.at("d/dir")).expect("folder");
        let local: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let items = f.sources(&local, &["x/dir"]);

        let ran = f.run(is_move, Some(Skip), &[], items, local);

        assert_eq!(f.tree("d"), ["dir\\a.txt=x"], "{is_move}");
        assert_eq!(
            ran.undo.exact_sent_dirs,
            std::collections::HashSet::from([f.at("x/dir")]),
            "{is_move}"
        );
    }
}

/// #3401: a job that opened a colliding folder hands over the names that the arriving folders really
/// have, from below its destination.
///
/// Fails when: the spelling of the source is handed over, or the folders above the destination are.
#[test]
fn the_real_names_of_the_arriving_folders_are_in_the_undo_record() {
    for is_move in [false, true] {
        let f = Fixture::new();
        f.put("x/dir/sub/a.txt", "x", 1);
        std::fs::create_dir_all(f.at("d/DIR/Sub")).expect("folder");
        let local: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let items = f.sources(&local, &["x/dir"]);

        let ran = f.run(is_move, Some(Skip), &[], items, local);

        assert_eq!(f.tree("d"), ["DIR\\Sub\\a.txt=x"], "{is_move}");
        assert_eq!(
            ran.undo.arrived_names,
            std::collections::HashMap::from([(
                f.at("x/dir/sub"),
                vec!["DIR".to_string(), "Sub".to_string()]
            )]),
            "{is_move}"
        );
        assert!(ran.undo.exact_sent_dirs.is_empty(), "{is_move}");
    }
}

/// A server-side transfer carries a folder as a whole, and a folder of another file system is then
/// streamed into it.
///
/// Fails when: only the folder itself counts as placed by the transfer, not what is in it.
#[test]
fn what_is_in_a_carried_folder_is_the_transfers_own() {
    let f = Fixture::new();
    for (dir, text) in [("x", "x"), ("y", "y")] {
        for name in ["a.txt", "b.txt", "sub/c.txt"] {
            f.put(&format!("{dir}/dir/{name}"), text, 1);
        }
    }
    let dest: Arc<dyn FileSystem> = CloudLike::new(true);
    let other: Arc<dyn FileSystem> = CloudLike::new(true);
    let mut items = f.sources(&dest, &["x/dir"]);
    items.extend(f.sources(&other, &["y/dir"]));

    let ran = f.run(true, None, &[OverwriteChoice::OverwriteAll], items, dest);

    // The one that was asked about is overwritten as answered.
    let arrived = f.tree("d");
    assert_eq!(arrived.iter().filter(|t| t.ends_with("=y")).count(), 1);
    assert_eq!(ran.left().len(), 2, "{arrived:?}");
    assert_eq!(f.tree("y").len(), 3, "nothing is removed at the source");
}

/// The same within one service: one folder goes as a whole, and files are placed in a folder of that
/// name (a copy that keeps the folders).
#[test]
fn files_placed_in_a_carried_folder_do_not_overwrite() {
    let f = Fixture::new();
    f.put("d/old.txt", "before", 9);
    f.put("x/old.txt", "new", 1);
    f.put("x/box/a.txt", "x", 1);
    f.put("y/box/a.txt", "y", 1);
    f.put("y/box/b.txt", "b", 1);
    let fs: Arc<dyn FileSystem> = CloudLike::new(true);
    let mut items = f.sources(&fs, &["x/old.txt", "x/box"]);
    items.extend(
        f.sources(&fs, &["y/box/a.txt", "y/box/b.txt"])
            .into_iter()
            .map(|item| item.with_rel_segments(vec!["Box".into()])),
    );

    let ran = f.run(true, None, &[OverwriteChoice::OverwriteAll], items, fs);

    assert_eq!(f.tree("d"), ["box\\a.txt=x", "box\\b.txt=b", "old.txt=new"]);
    assert_eq!(ran.left(), ["box\\a.txt"]);
    assert!(f.at("y/box/a.txt").exists());
}

/// "Keep both" places an item under a name that a later item can have itself.
///
/// Fails when: the number given by a server-side transfer is not noted.
#[test]
fn an_item_renamed_by_keep_both_is_not_overwritten() {
    for route in ROUTES {
        let f = Fixture::new();
        for name in ["a.txt", "b.txt"] {
            f.put(&format!("d/{name}"), "before", 9);
            f.put(&format!("x/{name}"), "x", 1);
        }
        f.put("y/a~1.txt", "y", 1);

        let ran = f.run_route(
            route,
            true,
            None,
            &[OverwriteChoice::KeepBoth, OverwriteChoice::OverwriteAll],
            &["x/a.txt", "x/b.txt", "y/a~1.txt"],
        );

        assert_eq!(
            f.tree("d"),
            ["a.txt=before", "a~1.txt=x", "b.txt=x"],
            "{route:?}"
        );
        assert_eq!(ran.left(), ["y\\a~1.txt"], "{route:?}");
    }
}

/// A file at the destination where the folders would be merged is an error, and nothing is removed.
#[test]
fn empty_folders_stay_if_a_file_is_in_the_way() {
    let f = Fixture::new();
    f.put("d/box", "file", 1);
    f.put("x/box/junk.tmp", "junk", 1);
    std::fs::create_dir_all(f.at("y/box")).unwrap();
    let (src, dest) = pair(Route::Streaming, NameEquivalence::IgnoreCase);
    let items = f
        .sources(&src, &["x/box", "y/box"])
        .into_iter()
        .map(excluding)
        .collect();

    let ran = f.run(true, Some(Overwrite), &[], items, dest);

    assert!(ran.result.is_err());
    assert!(f.at("y/box").exists());
    assert_eq!(f.tree("d"), ["box=file"]);
}

/// A source whose items may be converted on the way, as Google Drive's documents are. Only its kind
/// is looked at.
struct Converting;

impl FileSystem for Converting {
    fn list_directory(
        &self,
        _: &Path,
        _: &mut dyn ListingSink,
        _: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        unreachable!()
    }
    fn exists(&self, _: &Path) -> bool {
        unreachable!()
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        unreachable!()
    }
    fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
        unreachable!()
    }
    fn open_read(&self, _: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        unreachable!()
    }
    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        Some(self)
    }
}

impl crate::domain::file_system::ExportableFileSystem for Converting {
    fn export_plan(
        &self,
        _: &str,
        _: Option<crate::domain::file_system::ItemSubkind>,
    ) -> Option<crate::domain::file_system::ExportPlan> {
        unreachable!()
    }
    fn open_export(
        &self,
        _: &Path,
        _: &crate::domain::file_system::ExportPlan,
        _: &dyn Fn() -> bool,
    ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
        unreachable!()
    }
}

/// A document streamed as `report` lands as `report.docx`, and "Keep both" may number it in ways no
/// rule on names foresees (`report.v2~1` lands as `report.v2~2.docx`). So every server-side item in a
/// folder that such an item reaches first gets a call of its own, where the resolver compares it with
/// the name that was actually written (PR#3414 review P2). Other folders are not affected.
///
/// Fails when: the native items are told apart by their names.
#[test]
fn a_folder_with_converted_items_separates_what_follows() {
    use super::super::jobs::TransferGroup;
    let server: Arc<dyn FileSystem> = CloudLike::new(true);
    let group = |fs: &Arc<dyn FileSystem>, rel_dir: &[&str], names: &[&str]| TransferGroup {
        fs: fs.clone(),
        rel_dir: rel_dir.iter().map(|s| s.to_string()).collect(),
        items: names
            .iter()
            .map(|name| (PathBuf::from(format!("/x/{name}")), name.to_string(), None))
            .collect(),
        repeats_own: false,
    };
    let converting: Arc<dyn FileSystem> = Arc::new(Converting);
    let plain = CloudLike::new(false) as Arc<dyn FileSystem>;
    let natives = ["notes.txt", "report.v2~2.docx", "other.pdf"];
    for (first, separated) in [(&converting, true), (&plain, false)] {
        let groups = vec![
            group(first, &[], &["report.v2~1"]),
            group(&server, &[], &natives),
            group(&server, &["sub"], &natives),
        ];

        let groups = super::super::same_name::separate_repeats(groups, &[], server.as_ref());

        let calls: Vec<(String, Vec<&str>, bool)> = groups
            .iter()
            .map(|g| {
                (
                    g.rel_dir.join("/"),
                    g.items.iter().map(|i| i.1.as_str()).collect(),
                    g.repeats_own,
                )
            })
            .collect();
        let mut expected = vec![(String::new(), vec!["report.v2~1"], false)];
        if separated {
            expected.extend(natives.map(|n| (String::new(), vec![n], true)));
        } else {
            expected.push((String::new(), natives.to_vec(), false));
        }
        expected.push(("sub".to_string(), natives.to_vec(), false));
        assert_eq!(calls, expected, "converting={separated}");
    }
}

/// A move from a service that cannot remove an empty folder does not merge: the first folder is moved
/// whole and the other stays and is listed, instead of being left behind emptied and unlisted
/// (PR#3414 review P2, the owner's decision). A copy still merges.
///
/// Fails when: the folders are taken apart although their emptied sources cannot be removed.
#[test]
fn a_move_that_cannot_remove_folders_does_not_merge() {
    for route in ROUTES {
        for is_move in [false, true] {
            for empty in [false, true] {
                let f = Fixture::new();
                if empty {
                    std::fs::create_dir_all(f.at("x/box")).unwrap();
                    std::fs::create_dir_all(f.at("y/box")).unwrap();
                } else {
                    f.put("x/box/1.txt", "x", 1);
                    f.put("y/box/2.txt", "y", 1);
                }
                let src = Arc::new(CloudLike {
                    disk: LocalFileSystem::new(),
                    native: route == Route::ServerSide,
                    rule: NameEquivalence::IgnoreCase,
                    reads: Mutex::default(),
                    removes_empty_dirs: false,
                    refuses_folders: false,
                }) as Arc<dyn FileSystem>;
                let dest = match route {
                    Route::Streaming => CloudLike::new(false) as Arc<dyn FileSystem>,
                    Route::ServerSide => src.clone(),
                };
                let items = f.sources(&src, &["x/box", "y/box"]);
                let case = format!("{route:?} move={is_move} empty={empty}");

                let ran = f.run(is_move, Some(Overwrite), &[], items, dest);

                let merged: &[&str] = if empty {
                    &["box\\"]
                } else {
                    &["box\\1.txt=x", "box\\2.txt=y"]
                };
                if is_move {
                    let first: &[&str] = if empty { &["box\\"] } else { &["box\\1.txt=x"] };
                    assert_eq!(f.tree("d"), first, "{case}");
                    assert_eq!(ran.left(), ["y\\box"], "{case}");
                    assert!(!f.at("x/box").exists(), "{case}");
                    assert!(f.at("y/box").exists(), "{case}");
                } else {
                    assert_eq!(f.tree("d"), merged, "{case}");
                    assert_eq!(ran.left(), [""; 0], "{case}");
                }
            }
        }
    }
}

/// With exclude patterns, `x/box` is taken apart and a folder `box` is created anyway. A whole `y/box`
/// from a service that cannot remove an emptied folder then stays and is listed, instead of being
/// taken apart and left behind (PR#3414 review P2).
///
/// Fails when: the created folder lets the whole folder be taken apart.
#[test]
fn a_whole_folder_stays_beside_a_taken_apart_one() {
    for route in ROUTES {
        for empty in [false, true] {
            let f = Fixture::new();
            f.put("x/box/a.txt", "x", 1);
            f.put("x/box/ignored.tmp", "junk", 1);
            if empty {
                std::fs::create_dir_all(f.at("y/box")).unwrap();
            } else {
                f.put("y/box/b.txt", "y", 1);
            }
            let src = Arc::new(CloudLike {
                disk: LocalFileSystem::new(),
                native: route == Route::ServerSide,
                rule: NameEquivalence::IgnoreCase,
                reads: Mutex::default(),
                removes_empty_dirs: false,
                refuses_folders: false,
            }) as Arc<dyn FileSystem>;
            let dest = match route {
                Route::Streaming => CloudLike::new(false) as Arc<dyn FileSystem>,
                Route::ServerSide => src.clone(),
            };
            let items = f
                .sources(&src, &["x/box", "y/box"])
                .into_iter()
                .map(excluding)
                .collect();
            let case = format!("{route:?} empty={empty}");

            let ran = f.run(true, Some(Overwrite), &[], items, dest);

            assert_eq!(f.tree("d"), ["box\\a.txt=x"], "{case}");
            assert_eq!(ran.left(), ["y\\box"], "{case}");
            assert!(f.at("y/box").exists(), "{case}");
        }
    }
}

/// Fails when: a server-side route lists nothing for an item it skipped against an existing one
/// (#3420), lists it twice, or lists the item that was carried.
#[test]
fn a_skipped_existing_item_is_listed() {
    for route in ROUTES {
        for is_move in [false, true] {
            for attended in [false, true] {
                let f = Fixture::new();
                f.put("d/a.txt", "old", 2);
                f.put("x/a.txt", "new", 1);
                f.put("x/b.txt", "b", 1);
                let case = format!("{route:?} move={is_move} attended={attended}");

                let ran = if attended {
                    f.run_route(
                        route,
                        is_move,
                        None::<UnattendedPolicy>,
                        &[OverwriteChoice::Skip],
                        &["x/a.txt", "x/b.txt"],
                    )
                } else {
                    f.run_route(route, is_move, Skip, &[], &["x/a.txt", "x/b.txt"])
                };

                assert_eq!(
                    ran.rows(),
                    [("x\\a.txt".to_string(), UnfinishedKind::Skipped)],
                    "{case}"
                );
                assert_eq!(f.tree("d"), ["a.txt=old", "b.txt=b"], "{case}");
                assert!(f.at("x/a.txt").exists(), "{case}");
                assert_eq!(f.at("x/b.txt").exists(), !is_move, "{case}");
            }
        }
    }
}

/// Fails when: "Skip all" lists only the item it was asked about, or lists the carried one.
#[test]
fn skip_all_lists_every_skipped_item() {
    for route in ROUTES {
        let f = Fixture::new();
        f.put("d/a.txt", "old", 2);
        f.put("d/b.txt", "old", 2);
        f.put("x/a.txt", "new", 1);
        f.put("x/b.txt", "new", 1);
        f.put("x/c.txt", "c", 1);

        let ran = f.run_route(
            route,
            false,
            None::<UnattendedPolicy>,
            &[OverwriteChoice::SkipAll],
            &["x/a.txt", "x/b.txt", "x/c.txt"],
        );

        let mut rows = ran.rows();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            rows,
            [
                ("x\\a.txt".to_string(), UnfinishedKind::Skipped),
                ("x\\b.txt".to_string(), UnfinishedKind::Skipped),
            ],
            "{route:?}"
        );
        assert_eq!(
            f.tree("d"),
            ["a.txt=old", "b.txt=old", "c.txt=c"],
            "{route:?}"
        );
    }
}

/// Fails when: a "Keep both" entry of the names left as they are, or an overwrite, becomes a row.
#[test]
fn keep_both_and_overwrite_list_nothing() {
    for answer in [OverwriteChoice::KeepBoth, OverwriteChoice::Overwrite] {
        let f = Fixture::new();
        f.put("d/a.txt", "old", 2);
        f.put("x/a.txt", "new", 1);

        let ran = f.run_route(
            Route::ServerSide,
            false,
            None::<UnattendedPolicy>,
            &[answer],
            &["x/a.txt"],
        );

        assert_eq!(ran.rows(), [], "{answer:?}");
    }
}

/// Fails when: the skipped item and the repeat are merged into one row, or one of them is lost.
#[test]
fn a_skip_and_a_repeat_are_listed_once_each() {
    for is_move in [false, true] {
        let f = Fixture::new();
        f.put("d/a.txt", "old", 2);
        f.put("x/a.txt", "x", 1);
        f.put("y/a.txt", "y", 1);

        let ran = f.run_route(
            Route::ServerSide,
            is_move,
            Skip,
            &[],
            &["x/a.txt", "y/a.txt"],
        );

        let mut rows = ran.rows();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            rows,
            [
                ("x\\a.txt".to_string(), UnfinishedKind::Skipped),
                ("y\\a.txt".to_string(), UnfinishedKind::SameNameInTransfer),
            ],
            "move={is_move}"
        );
    }
}

/// Fails when: an item the file system already reported in `unfinished` is listed a second time by
/// the job layer (the promise in `filesystem_requirements.md`, #3420).
#[test]
fn an_item_the_file_system_reported_is_not_listed_twice() {
    use super::super::UnfinishedRows;
    use super::super::jobs::TransferGroup;
    use crate::domain::file_system::UnfinishedItem;
    let server: Arc<dyn FileSystem> = CloudLike::new(true);
    let ui = Answers(Mutex::new(Vec::new()));
    let mut conflict = ConflictResolver::with_unattended(&ui, true, Skip);
    assert_eq!(
        conflict.resolve(&ConflictInfo::named("a.txt")),
        ConflictResolution::Skip
    );
    assert_eq!(
        conflict.resolve(&ConflictInfo::named("b.txt")),
        ConflictResolution::Skip
    );
    let group = TransferGroup {
        fs: server.clone(),
        rel_dir: Vec::new(),
        items: ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| (PathBuf::from(format!("/x/{name}")), name.to_string(), None))
            .collect(),
        repeats_own: false,
    };
    let reported = [UnfinishedItem::from_path(
        PathBuf::from("/x/a.txt"),
        UnfinishedKind::Skipped,
    )];
    let mut rows = UnfinishedRows::new();

    super::super::same_name::list_skipped(&conflict, server.as_ref(), &group, &reported, &mut rows);

    let listed: Vec<&str> = rows.items().iter().map(|row| row.name.as_str()).collect();
    assert_eq!(listed, ["b.txt"]);
}

/// Fails when: a skip is matched by the name only, so that an FS that attached the source
/// (`ConflictInfo::for_source`) lists the item that merely has the recorded name (#3420).
#[test]
fn a_skip_is_attributed_by_source_identity() {
    use super::super::UnfinishedRows;
    use super::super::jobs::TransferGroup;
    let server: Arc<dyn FileSystem> = CloudLike::new(true);
    let ui = Answers(Mutex::new(Vec::new()));
    let mut conflict = ConflictResolver::with_unattended(&ui, true, Skip);
    assert_eq!(
        conflict.resolve(&ConflictInfo::named("new.txt").for_source(Path::new("/x/old.txt"))),
        ConflictResolution::Skip
    );
    let group = TransferGroup {
        fs: server.clone(),
        rel_dir: Vec::new(),
        items: ["old.txt", "new.txt"]
            .iter()
            .map(|name| (PathBuf::from(format!("/x/{name}")), name.to_string(), None))
            .collect(),
        repeats_own: false,
    };
    let mut rows = UnfinishedRows::new();

    super::super::same_name::list_skipped(&conflict, server.as_ref(), &group, &[], &mut rows);

    let listed: Vec<&Path> = rows.items().iter().map(|row| row.src.as_path()).collect();
    assert_eq!(listed, [Path::new("/x/old.txt")]);
}

// ---- An item of the other kind at the destination (#3423) ----

/// Either two instances, or one that transfers by itself and refuses folders.
fn refusing_route(route: Route) -> (Arc<dyn FileSystem>, Arc<dyn FileSystem>) {
    match route {
        Route::Streaming => (CloudLike::new(false), CloudLike::new(false)),
        Route::ServerSide => {
            let mut fs = CloudLike::new(true);
            Arc::get_mut(&mut fs).expect("unshared").refuses_folders = true;
            (fs.clone(), fs)
        }
    }
}

fn other_kind() -> UnfinishedKind {
    UnfinishedKind::Failed {
        detail: crate::domain::file_system::FailureDetail::other_kind(),
    }
}

/// Both items stay, a move keeps the source, the list names the item and the reason, and the rest is
/// carried.
///
/// Fails when: the existing item is replaced, the transfer stops, the row is missing (or says
/// "skipped"), or a move removes the source of an item that was not carried — the empty folder is the
/// one that looks carried when the failure to create it is ignored.
#[test]
fn an_item_of_the_other_kind_is_left_alone() {
    for route in ROUTES {
        for is_move in [false, true] {
            for (policy, answers) in [
                (Some(Overwrite), &[][..]),
                (None, &[OverwriteChoice::OverwriteAll][..]),
            ] {
                let f = Fixture::new();
                f.put("x/file", "new", 1);
                f.put("x/dir/in.txt", "new", 1);
                std::fs::create_dir(f.at("x/empty")).unwrap();
                f.put("x/ok.txt", "ok", 1);
                f.put("d/file/old.txt", "old", 9);
                f.put("d/dir", "old dir", 9);
                f.put("d/empty", "old empty", 9);
                let (src, dest) = refusing_route(route);
                let items = f.sources(&src, &["x/file", "x/dir", "x/empty", "x/ok.txt"]);

                let ran = f.run(is_move, policy, answers, items, dest);

                let case = format!("{route:?} move={is_move} {policy:?}");
                let mut rows = ran.rows();
                rows.sort_by(|a, b| a.0.cmp(&b.0));
                assert_eq!(
                    rows,
                    ["x\\dir", "x\\empty", "x\\file"].map(|at| (at.to_string(), other_kind())),
                    "{case}"
                );
                assert_eq!(
                    f.tree("d"),
                    [
                        "dir=old dir",
                        "empty=old empty",
                        "file\\old.txt=old",
                        "ok.txt=ok"
                    ],
                    "{case}"
                );
                let mut left = vec!["dir\\in.txt=new", "empty\\", "file=new"];
                if !is_move {
                    left.push("ok.txt=ok");
                }
                assert_eq!(f.tree("x"), left, "{case}");
                assert!(!ran.undo.overwrote, "{case}: nothing was overwritten");
            }
        }
    }
}

/// The same inside a folder that is merged (streaming). Fails when: only the top level is looked at, or
/// the source folder is taken for fully carried.
#[test]
fn an_item_of_the_other_kind_is_left_alone_inside_a_merged_folder() {
    let f = Fixture::new();
    f.put("x/m/sub/file", "new", 1);
    f.put("x/m/sub/dir/in.txt", "new", 1);
    f.put("x/m/sub/ok.txt", "ok", 1);
    f.put("d/m/sub/file/old.txt", "old", 9);
    f.put("d/m/sub/dir", "old dir", 9);

    let ran = f.run_route(Route::Streaming, true, Overwrite, &[], &["x/m"]);

    let mut rows = ran.rows();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        rows,
        ["sub\\dir", "sub\\file"].map(|at| (at.to_string(), other_kind()))
    );
    assert_eq!(
        f.tree("d"),
        [
            "m\\sub\\dir=old dir",
            "m\\sub\\file\\old.txt=old",
            "m\\sub\\ok.txt=ok"
        ]
    );
    assert!(f.at("x/m/sub/dir/in.txt").exists());
    assert!(f.at("x/m/sub/file").exists());
}

/// After a folder was refused against the user's file, a file of the same name in the same transfer
/// still replaces that file: nothing of the transfer is there. Fails when: the refused name counts as
/// placed, so that the second item is listed as having the name of another one.
#[test]
fn a_refused_item_does_not_hold_the_name() {
    let f = Fixture::new();
    f.put("x/n/in.txt", "in", 1);
    f.put("y/n", "new", 1);
    f.put("d/n", "old", 9);
    let (src, dest) = refusing_route(Route::ServerSide);
    let items = f.sources(&src, &["x/n", "y/n"]);

    let ran = f.run(false, None, &[OverwriteChoice::OverwriteAll], items, dest);

    assert_eq!(ran.rows(), [("x\\n".to_string(), other_kind())]);
    assert_eq!(f.tree("d"), ["n=new"]);
}

/// A folder sync does not report success for an item the server-side FS refused. The other kind can
/// only appear after the scan, which splits such a pair into a deletion and a copy.
///
/// Fails when: the sync looks only at the result of `copy_items`.
#[test]
fn a_sync_names_the_refused_items() {
    use super::super::{SyncApplyJob, SyncScanJob};
    use crate::application::folder_sync::{SyncMode, SyncPlan, SyncScan};
    use crate::domain::virtual_path::VirtualPath;
    let f = Fixture::new();
    f.put("x/sub/n", "new", 1);
    f.put("x/sub/ok.txt", "ok", 1);
    std::fs::create_dir(f.at("d/sub")).unwrap();
    let (left, right) = refusing_route(Route::ServerSide);
    let execute = |job: &dyn FileJob, answers: &[OverwriteChoice]| {
        let ui = Answers(Mutex::new(answers.to_vec()));
        let cancel = AtomicBool::new(false);
        job.execute(&JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &|_: ProgressInfo| {},
            cancellation_token: &cancel,
            ui: &ui,
            archive_password: None,
            transfer_undo: Default::default(),
            transfer_report: Default::default(),
        })
    };
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    execute(
        &SyncScanJob {
            source_root: VirtualPath::from_physical(f.at("x")),
            target_root: VirtualPath::from_physical(f.at("d")),
            source_fs: left.clone(),
            target_fs: right.clone(),
            collected: collected.clone(),
            timestamp_tolerance: Default::default(),
            compare_content: false,
        },
        &[],
    )
    .expect("the scan succeeds");
    let plan = SyncPlan::from_scan(&collected.lock().unwrap(), SyncMode::Update);
    f.put("d/sub/n/old.txt", "old", 9);

    let result = execute(
        &SyncApplyJob {
            plan,
            source_fs: left,
            target_fs: right,
            hwnd: None,
            timestamp_tolerance: Default::default(),
            virtual_trash: None,
        },
        &[OverwriteChoice::Overwrite],
    );

    let Err(AppError::ItemsNotSynced { names, .. }) = &result else {
        panic!("{result:?}");
    };
    assert!(names.contains("sub/n"), "{names}");
    assert_eq!(f.tree("d"), ["sub\\n\\old.txt=old", "sub\\ok.txt=ok"]);
}
