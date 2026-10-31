//! The behavior as a job of the list's CSV/TSV export (#1366).
//!
//! Formatting itself is covered by the unit tests of `application::list_export`, so what is
//! checked here is the **behavior as a job** — recursion placing children right after the
//! parent's row, not descending into a reparse point, the export completing even if there are
//! unreadable branches, cancellation, and the contents of the output file.

use super::super::*;
use crate::application::list_export::{ExportColumn, ExportOptions, ExportRow, render};
use crate::domain::file_system::{FileItem, FileType};
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const ROOT: &str = r"C:\work";

/// The attribute bit of a reparse point (symbolic link / junction).
const REPARSE: u32 = 0x0000_0400;

fn path(rel: &str) -> PathBuf {
    PathBuf::from(format!(r"{ROOT}\{rel}"))
}

fn file_item(rel: &str, size: u64, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::File, size, None, attributes)
}

fn dir_item(rel: &str, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::Directory, 0, None, attributes)
}

fn target_for(fs: &Arc<MockFileSystem>, item: FileItem) -> ExportTarget {
    let source = if item.is_dir() {
        Some((fs.clone() as Arc<dyn FileSystem>, item.path.clone()))
    } else {
        None
    };
    let location =
        crate::domain::virtual_path::VirtualPath::from_string(&item.path.to_string_lossy());
    ExportTarget {
        item,
        location,
        source,
    }
}

/// How the "Path" column is built. A mark (`@`) is added so that the output shows it was **built
/// by this function from the item's `path`** (an implementation that appends the name to the
/// parent's display path would not take this form).
fn marked_display_path() -> crate::application::list_export::DisplayPathFn {
    Arc::new(|_location, item: &FileItem| format!("@{}", item.path.to_string_lossy()))
}

/// Runs a job on its own (without going through a worker thread).
fn run(job: &dyn FileJob, token: &AtomicBool) -> Result<(), AppError> {
    let record = |_info: ProgressInfo| {};
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

fn export_job(
    targets: Vec<ExportTarget>,
    dest: PathBuf,
    outcome: &Arc<Mutex<ExportOutcome>>,
    recursive: bool,
) -> ExportListJob {
    ExportListJob {
        targets,
        options: ExportOptions {
            recursive,
            // Rows are compared line by line, so the BOM is removed (whether there is a BOM is
            // checked by the tests on the `list_export` side).
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            ..ExportOptions::default()
        },
        display_path: marked_display_path(),
        dest,
        outcome: outcome.clone(),
    }
}

/// With recursion on, descendants are placed right after the parent's row, and the path column
/// is built from each item.
#[test]
fn recursive_children_are_interleaved_after_their_parent() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("top.txt", 1, 0), dir_item("sub", 0)],
    );
    fs.set_directory_listing(path("sub"), vec![file_item(r"sub\deep.txt", 2, 0)]);

    let targets = vec![
        target_for(&fs, file_item("top.txt", 1, 0)),
        target_for(&fs, dir_item("sub", 0)),
    ];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, true);
    assert_eq!(job.op_type(), file_op::EXPORT_LIST);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let written = std::fs::read(&dest).expect("the output file should have been written");
    let text = String::from_utf8(written).expect("it should be UTF-8");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        vec![
            format!(
                "{},{}",
                ExportColumn::Name.header_label(),
                ExportColumn::Path.header_label()
            )
            .as_str(),
            r"top.txt,@C:\work\top.txt",
            r"sub,@C:\work\sub",
            r"deep.txt,@C:\work\sub\deep.txt",
        ],
        "children should be placed right after the parent (sub): {lines:?}"
    );
    assert_eq!(outcome.lock().unwrap().rows, 3);
}

/// **The path of a row below is not built by appending the name to the parent's display path,
/// but from the child item the FS returned.**
///
/// Children on Google Drive / Box come back with an ID such as `gdrive://{id}`, and the display
/// path becomes the ID's URL. Appending `/report.pdf` to the parent's display path
/// (`…open?id=PARENT`) gives a string that points nowhere (PR review finding).
#[test]
fn child_path_comes_from_the_child_item_not_the_parent_display_path() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let parent = FileItem::new(
        "folder".to_string(),
        PathBuf::from("gdrive://PARENT"),
        FileType::Directory,
        0,
        None,
        0,
    );
    let child = FileItem::new(
        "report.pdf".to_string(),
        PathBuf::from("gdrive://CHILD"),
        FileType::File,
        1,
        None,
        0,
    );
    fs.set_directory_listing(PathBuf::from("gdrive://PARENT"), vec![child]);

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(vec![target_for(&fs, parent)], dest.clone(), &outcome, true);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let text = std::fs::read_to_string(&dest).unwrap();
    let rows: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(
        rows,
        vec!["folder,@gdrive://PARENT", "report.pdf,@gdrive://CHILD"],
        "a child's path should be built from the child's item"
    );
}

/// **Rows below a connection file system appear with a location built from the parent's
/// location** (#2434).
///
/// The child `path` that an SFTP enumeration returns is a boundary path such as
/// `/home/alice/dir/a.txt`, and reading the location from the item alone turns it into `Physical`
/// and drops the scheme, host and port. The same goes for a grandchild (the 2nd level of
/// recursion). Even when the origin is the canonical URL of a `PerItem` row (pinned, etc.), the
/// descended child is a boundary path, so it takes the same form.
#[test]
fn descendants_of_a_connection_fs_keep_scheme_and_host() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let dir_path = PathBuf::from("/home/alice/dir");
    let boundary = |p: &str, ft: FileType| {
        let name = p.rsplit('/').next().unwrap().to_string();
        FileItem::new(name, PathBuf::from(p), ft, 1, None, 0)
    };
    fs.set_directory_listing(
        dir_path.clone(),
        vec![
            boundary("/home/alice/dir/a.txt", FileType::File),
            boundary("/home/alice/dir/sub", FileType::Directory),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from("/home/alice/dir/sub"),
        vec![boundary("/home/alice/dir/sub/b.txt", FileType::File)],
    );
    let location = crate::domain::virtual_path::VirtualPath::from_string(
        "sftp://alice@host:22/home/alice/dir",
    );
    let top = boundary("/home/alice/dir", FileType::Directory);
    let target = ExportTarget {
        item: top,
        location,
        source: Some((fs.clone() as Arc<dyn FileSystem>, dir_path)),
    };

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let mut job = export_job(vec![target], dest.clone(), &outcome, true);
    job.display_path = Arc::new(|location, _item| location.to_canonical_url());
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let text = std::fs::read_to_string(&dest).unwrap();
    let rows: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    for row in &rows {
        assert!(
            row.contains("sftp://") && row.contains("host:22"),
            "the scheme, host and port should remain: {row}"
        );
    }
    assert!(rows[1].ends_with("/home/alice/dir/a.txt"), "{rows:?}");
    assert!(rows[3].ends_with("/home/alice/dir/sub/b.txt"), "{rows:?}");
}

/// With recursion off, nothing below appears (only the top-level rows).
#[test]
fn non_recursive_does_not_descend() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(ROOT), vec![file_item("top.txt", 1, 0)]);
    let targets = vec![target_for(&fs, dir_item("sub", 0))];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let text = std::fs::read_to_string(&dest).unwrap();
    assert_eq!(
        text.lines().count(),
        2,
        "only the header + 1 top-level row: {text:?}"
    );
    assert_eq!(outcome.lock().unwrap().rows, 1);
}

/// It does not descend into a reparse-point folder.
#[test]
fn reparse_point_directories_are_not_descended_into() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // No enumeration is set up = if it tried to descend, the enumeration would fail and
    // unreadable would increase. Not setting it up indirectly confirms that it "was not called".
    let junction = dir_item("junction", REPARSE);
    let targets = vec![target_for(&fs, junction)];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, true);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let text = std::fs::read_to_string(&dest).unwrap();
    assert_eq!(
        text.lines().count(),
        2,
        "only the reparse point's own row, with nothing below: {text:?}"
    );
    let out = outcome.lock().unwrap();
    assert_eq!(out.rows, 1);
    assert_eq!(
        out.unreadable, 0,
        "it did not descend, so no enumeration failure should occur"
    );
}

/// The export completes even if there are unreadable branches, and `unreadable` is counted.
#[test]
fn unreadable_branch_is_counted_but_export_still_completes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("top.txt", 1, 0), dir_item("locked", 0)],
    );
    // No listing is set for "locked" = the enumeration fails.

    let targets = vec![
        target_for(&fs, file_item("top.txt", 1, 0)),
        target_for(&fs, dir_item("locked", 0)),
    ];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, true);
    assert!(
        run(&job, &AtomicBool::new(false)).is_ok(),
        "a single unreadable branch does not fail the whole job"
    );

    let out = outcome.lock().unwrap();
    assert_eq!(out.rows, 2, "2 rows: top.txt and locked (itself)");
    assert_eq!(out.unreadable, 1);
    assert!(
        dest.exists(),
        "the output for what could be read should be written"
    );
}

/// With an already-canceled token it returns `Err(OperationCancelled)` and `dest` is not
/// created.
#[test]
fn cancelled_token_aborts_without_writing_the_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let targets = vec![target_for(&fs, file_item("top.txt", 1, 0))];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);
    let result = run(&job, &AtomicBool::new(true));

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(
        !dest.exists(),
        "the output file must not be left on cancellation"
    );
}

/// **If canceled midway through the export, it stops without writing the rest, and leaves
/// neither the destination nor a temporary file.**
///
/// Previously it did not check for cancellation between formatting and writing, so even when
/// stopped it ran to the end, replaced the destination, and was treated as a success (PR review
/// finding). The token is raised at the moment the "Path" of the 2nd row is built, and this
/// checks that the 3rd and later rows are not built and that the output folder stays empty.
#[test]
fn cancellation_during_writing_stops_and_leaves_nothing_behind() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let targets = vec![
        target_for(&fs, file_item("a.txt", 1, 0)),
        target_for(&fs, file_item("b.txt", 1, 0)),
        target_for(&fs, file_item("c.txt", 1, 0)),
    ];
    let token = Arc::new(AtomicBool::new(false));
    let made = Arc::new(AtomicUsize::new(0));

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let mut job = export_job(targets, dest.clone(), &outcome, false);
    job.display_path = {
        let token = token.clone();
        let made = made.clone();
        Arc::new(move |_location, item: &FileItem| {
            if made.fetch_add(1, Ordering::SeqCst) == 1 {
                token.store(true, Ordering::SeqCst);
            }
            item.name.clone()
        })
    };

    let result = run(&job, &token);

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(
        made.load(Ordering::SeqCst),
        2,
        "must not build even the rows after cancellation"
    );
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        left.is_empty(),
        "must leave neither the destination nor a temporary file: {left:?}"
    );
}

/// The contents of the output file match the result of `render`.
#[test]
fn output_file_matches_render_result() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let item = file_item("top.txt", 1, 0);
    let targets = vec![target_for(&fs, item.clone())];
    let targets_location = targets[0].location.clone();

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let expected = render(
        &[ExportRow::from_item(
            &item,
            (job.display_path)(&targets_location, &item),
        )],
        &job.options,
    );
    let actual = std::fs::read(&dest).unwrap();
    assert_eq!(actual, expected);
}

/// Exporting to a folder whose ACL denies creating files stops with the dedicated message
/// (`WriteAccessDenied`) (#2725). The denial shows up when creating the temporary file, but
/// `tempfile` wraps that os error in a `PathError`, so `admin_required_or`, which decides by
/// code, left it as a plain I/O error.
#[test]
fn access_denied_on_creating_the_temp_file_is_reported_as_write_access_denied() {
    /// Removes the deny ACE and then lets the tempdir be deleted (as with `DenyAceGuard` in
    /// `zip_edit/tests.rs`, only the folder's own ACE is removed. If an ACE inherited by children
    /// is added, remove it from the children as well).
    struct DenyAceGuard<'a> {
        dir: &'a std::path::Path,
        sid: &'static str,
    }
    impl Drop for DenyAceGuard<'_> {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .args([
                    &*self.dir.to_string_lossy(),
                    "/remove:d",
                    &format!("*{}", self.sid),
                ])
                .output();
        }
    }

    let sid = crate::infrastructure::user_sid::current_user_sid().expect("user SID");
    let dir = tempfile::tempdir().expect("temp dir");
    let protected = dir.path().join("protected");
    std::fs::create_dir(&protected).unwrap();
    let _guard = DenyAceGuard {
        dir: &protected,
        sid,
    };
    let out = std::process::Command::new("icacls")
        .args([
            &*protected.to_string_lossy(),
            "/deny",
            &format!("*{sid}:(WD)"),
        ])
        .output()
        .expect("failed to launch icacls");
    assert!(out.status.success(), "icacls /deny failed");

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let targets = vec![target_for(&fs, file_item("top.txt", 1, 0))];
    let dest = protected.join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);

    match run(&job, &AtomicBool::new(false)) {
        Err(AppError::WriteAccessDenied(p)) => assert_eq!(p, dest.display().to_string()),
        other => panic!("should stop with WriteAccessDenied(dest): {other:?}"),
    }
}

/// The completion route is `GenericNoRefresh` (it only scans and creates one new file and does
/// not change existing entities, so there is no reason to re-enumerate).
#[test]
fn completion_route_uses_the_progress_dialog_without_relisting() {
    assert_eq!(
        file_op::completion_route(file_op::EXPORT_LIST),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

// ---------------------------------------------------------------------------
// Copying the folder structure (#1365). `CopyDirTreeJob` uses the same traversal rule as
// `ExportListJob::walk_children`, in a form that emits no files and builds relative-path rows.
// ---------------------------------------------------------------------------

fn tree_root(fs: &Arc<MockFileSystem>, rel: &str, emit_self: bool, descend: bool) -> DirTreeRoot {
    let p = path(rel);
    DirTreeRoot {
        name: p.file_name().unwrap().to_string_lossy().into_owned(),
        fs: fs.clone() as Arc<dyn FileSystem>,
        path: p,
        emit_self,
        descend,
    }
}

fn run_tree(roots: Vec<DirTreeRoot>) -> (Result<(), AppError>, CopyDirTreeOutcome) {
    let outcome = Arc::new(Mutex::new(CopyDirTreeOutcome::default()));
    let job = CopyDirTreeJob {
        roots,
        outcome: outcome.clone(),
    };
    assert_eq!(job.op_type(), file_op::COPY_DIR_TREE);
    assert_eq!(job.lane(), JobLane::Concurrent);
    let result = run(&job, &AtomicBool::new(false));
    let out = outcome.lock().unwrap().clone();
    (result, out)
}

/// Only folders appear, as relative paths starting from the selected folder's name, in
/// depth-first, lowercase order.
#[test]
fn copy_dir_tree_lists_dirs_only_relative_depth_first() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        path("T"),
        vec![
            dir_item(r"T\b", 0),
            dir_item(r"T\a", 0),
            file_item(r"T\f.txt", 1, 0),
        ],
    );
    fs.set_directory_listing(
        path(r"T\a"),
        vec![file_item(r"T\a\y.txt", 1, 0), dir_item(r"T\a\x", 0)],
    );
    fs.set_directory_listing(path(r"T\a\x"), vec![]);
    fs.set_directory_listing(path(r"T\b"), vec![]);

    let (result, out) = run_tree(vec![tree_root(&fs, "T", true, true)]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["T", r"T\a", r"T\a\x", r"T\b"]);
    assert_eq!(out.unreadable, 0);
}

/// Names are sorted ignoring case, and `..` is not emitted.
#[test]
fn copy_dir_tree_sorts_case_insensitively_and_skips_parent_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let parent = FileItem::new(
        "..".to_string(),
        PathBuf::from(ROOT),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    fs.set_directory_listing(
        path("T"),
        vec![
            dir_item(r"T\beta", 0),
            parent,
            dir_item(r"T\Alpha", 0),
            dir_item(r"T\gamma", 0),
        ],
    );
    fs.set_directory_listing(path(r"T\beta"), vec![]);
    fs.set_directory_listing(path(r"T\Alpha"), vec![]);
    fs.set_directory_listing(path(r"T\gamma"), vec![]);

    let (_, out) = run_tree(vec![tree_root(&fs, "T", true, true)]);
    assert_eq!(out.lines, vec!["T", r"T\Alpha", r"T\beta", r"T\gamma"]);
}

/// With "everything below the current folder", the origin's own row is not emitted, and rows
/// start from the children's names.
#[test]
fn copy_dir_tree_from_current_omits_the_base_itself() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![dir_item("sub1", 0), file_item("note.txt", 1, 0)],
    );
    fs.set_directory_listing(path("sub1"), vec![dir_item(r"sub1\a", 0)]);
    fs.set_directory_listing(path(r"sub1\a"), vec![]);

    let root = DirTreeRoot {
        name: "work".to_string(),
        fs: fs.clone() as Arc<dyn FileSystem>,
        path: PathBuf::from(ROOT),
        emit_self: false,
        descend: true,
    };
    let (result, out) = run_tree(vec![root]);
    assert!(result.is_ok());
    assert_eq!(
        out.lines,
        vec!["sub1", r"sub1\a"],
        "the origin's name does not appear in rows"
    );
}

/// A relative path is built by joining the names walked. Even on an ID-based FS (where a child's
/// `path` is not a sequence of names) the row is a sequence of display names, and the next level
/// is descended into with `item.path`.
#[test]
fn copy_dir_tree_names_come_from_the_walk_not_from_the_paths() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let dir = |name: &str, id: &str| {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{id}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    };
    fs.set_directory_listing(PathBuf::from("gdrive://ROOT"), vec![dir("child", "C1")]);
    fs.set_directory_listing(PathBuf::from("gdrive://C1"), vec![dir("grand", "G1")]);
    fs.set_directory_listing(PathBuf::from("gdrive://G1"), vec![]);

    let root = DirTreeRoot {
        name: "Template".to_string(),
        fs: fs.clone() as Arc<dyn FileSystem>,
        path: PathBuf::from("gdrive://ROOT"),
        emit_self: true,
        descend: true,
    };
    let (_, out) = run_tree(vec![root]);
    assert_eq!(
        out.lines,
        vec!["Template", r"Template\child", r"Template\child\grand"]
    );
}

/// A child that is a reparse point emits only its row and is not descended into (no enumeration
/// is set up = descending would increase unreadable). The same applies when the origin is a
/// reparse point (`descend = false`).
#[test]
fn copy_dir_tree_does_not_descend_into_reparse_points() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        path("T"),
        vec![dir_item(r"T\junction", REPARSE), dir_item(r"T\real", 0)],
    );
    fs.set_directory_listing(path(r"T\real"), vec![]);

    let (result, out) = run_tree(vec![
        tree_root(&fs, "T", true, true),
        tree_root(&fs, "J", true, false),
    ]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["T", r"T\junction", r"T\real", "J"]);
    assert_eq!(
        out.unreadable, 0,
        "it did not descend, so no enumeration failure should occur"
    );
}

/// If the selected origin itself is a junction, only its row is emitted and it is not descended
/// into even when `descend` is true (#1365). A tree node has no reparse attribute, so an origin
/// selected from the tree always arrives with `descend` true — unless the job looks up the
/// origin's entity and checks, it would copy the whole structure behind the link.
#[test]
fn copy_dir_tree_does_not_descend_into_a_reparse_root() {
    let link = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    link.set_directory_listing(path("J"), vec![dir_item(r"J\inside", 0)]);
    let (result, out) = run_tree(vec![tree_root(&link, "J", true, true)]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["J"], "nothing inside the link is emitted");

    // Control: a real folder is descended into (confirming that the result above is not an
    // enumeration failure).
    let real = Arc::new(MockFileSystem::new(vec![]));
    real.set_directory_listing(path("J"), vec![dir_item(r"J\inside", 0)]);
    real.set_directory_listing(path(r"J\inside"), vec![]);
    let (result, out) = run_tree(vec![tree_root(&real, "J", true, true)]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["J", r"J\inside"]);
}

/// A branch whose enumeration failed is counted in `unreadable` and processing continues, and
/// the other branches appear (the failed branch's own row appears too).
#[test]
fn copy_dir_tree_counts_unreadable_branches_and_continues() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        path("T"),
        vec![dir_item(r"T\locked", 0), dir_item(r"T\ok", 0)],
    );
    fs.set_directory_listing(path(r"T\ok"), vec![dir_item(r"T\ok\deep", 0)]);
    fs.set_directory_listing(path(r"T\ok\deep"), vec![]);
    // No enumeration is set up for `locked` = the enumeration fails.

    let (result, out) = run_tree(vec![tree_root(&fs, "T", true, true)]);
    assert!(
        result.is_ok(),
        "a single unreadable branch does not fail the whole job"
    );
    assert_eq!(
        out.lines,
        vec!["T", r"T\locked", r"T\ok", r"T\ok\deep"],
        "the other branches appear"
    );
    assert_eq!(out.unreadable, 1);
}

/// If already canceled, it is `Err(OperationCancelled)` and no result is written.
#[test]
fn copy_dir_tree_cancelled_writes_no_outcome() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(path("T"), vec![dir_item(r"T\a", 0)]);
    fs.set_directory_listing(path(r"T\a"), vec![]);

    let outcome = Arc::new(Mutex::new(CopyDirTreeOutcome::default()));
    let job = CopyDirTreeJob {
        roots: vec![tree_root(&fs, "T", true, true)],
        outcome: outcome.clone(),
    };
    let result = run(&job, &AtomicBool::new(true));
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(outcome.lock().unwrap().lines.is_empty());
}

/// The completion route is `GenericNoRefresh` (it only reads and changes nothing).
#[test]
fn copy_dir_tree_completion_route_does_not_refresh() {
    assert_eq!(
        file_op::completion_route(file_op::COPY_DIR_TREE),
        file_op::CompletionRoute::GenericNoRefresh
    );
}
