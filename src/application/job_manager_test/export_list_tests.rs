//! 一覧の CSV/TSV エクスポート（#1366）ジョブとしての振る舞い。
//!
//! 書式化そのものは `application::list_export` のユニットテストが押さえているので、ここは
//! **ジョブとしての振る舞い**——再帰が親の行の直後に子を並べること、reparse point へ降りない
//! こと、読めない枝があっても書き出しは完了すること、キャンセル、出力ファイルの中身——を見る。

use super::super::*;
use crate::application::list_export::{ExportColumn, ExportOptions, ExportRow, render};
use crate::domain::file_system::{FileItem, FileType};
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const ROOT: &str = r"C:\work";

/// reparse point（シンボリックリンク / ジャンクション）の属性ビット。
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

/// 「パス」列の作り方。印（`@`）を付けて、**項目の `path` からこの関数で作った**ことが
/// 出力で見分けられるようにする（親の表示パスへ名前を継ぐ実装ではこの形にならない）。
fn marked_display_path() -> crate::application::list_export::DisplayPathFn {
    Arc::new(|_location, item: &FileItem| format!("@{}", item.path.to_string_lossy()))
}

/// ジョブを単体で（ワーカースレッドを介さず）実行する。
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
            // 行単位で比べるので BOM は外す（BOM の有無は `list_export` 側のテストが見る）。
            bom: false,
            columns: vec![ExportColumn::Name, ExportColumn::Path],
            ..ExportOptions::default()
        },
        display_path: marked_display_path(),
        dest,
        outcome: outcome.clone(),
    }
}

/// 再帰オンでは子孫が親の行の直後に並び、パス列は各項目から作られる。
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

    let written = std::fs::read(&dest).expect("出力ファイルが書かれているはず");
    let text = String::from_utf8(written).expect("UTF-8 のはず");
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
        "子は親（sub）の直後に並ぶべき: {lines:?}"
    );
    assert_eq!(outcome.lock().unwrap().rows, 3);
}

/// **配下の行のパスは、親の表示パスへ名前を継がず、FS が返した子の項目から作る。**
///
/// Google Drive / Box の子は `gdrive://{id}` のような ID で返り、表示パスは ID の URL に
/// なる。親の表示パス（`…open?id=PARENT`）へ `/report.pdf` を継ぐと、どこも指さない
/// 文字列になる（PR レビュー指摘）。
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
        "子のパスは子の項目から作るべき"
    );
}

/// **接続型 FS の配下の行は、親の所在から組んだ所在で出る**（#2434）。
///
/// SFTP の列挙が返す子の `path` は `/home/alice/dir/a.txt` という境界パスで、項目だけから所在を
/// 読むと `Physical` に化けてスキーム・ホスト・ポートが落ちる。孫（再帰の 2 段目）も同じ。
/// 基点が `PerItem`（ピン留め等）の行の正規 URL であっても、降りた子は境界パスなので同じ形になる。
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
            "スキームとホスト・ポートが残るべき: {row}"
        );
    }
    assert!(rows[1].ends_with("/home/alice/dir/a.txt"), "{rows:?}");
    assert!(rows[3].ends_with("/home/alice/dir/sub/b.txt"), "{rows:?}");
}

/// 再帰オフでは配下は出ない（トップレベルの行だけ）。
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
        "見出し + トップレベル 1 行のみ: {text:?}"
    );
    assert_eq!(outcome.lock().unwrap().rows, 1);
}

/// reparse point のフォルダーへは降りない。
#[test]
fn reparse_point_directories_are_not_descended_into() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 列挙を設定しない＝もし降りようとしたら列挙失敗で unreadable が増えてしまう。設定しない
    // ことで「呼ばれていない」ことを間接的に確かめる。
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
        "reparse point 自身の行だけで、配下は無いはず: {text:?}"
    );
    let out = outcome.lock().unwrap();
    assert_eq!(out.rows, 1);
    assert_eq!(out.unreadable, 0, "降りていないので列挙失敗も起きないはず");
}

/// 読めない枝があっても書き出しは完了し、`unreadable` が数えられる。
#[test]
fn unreadable_branch_is_counted_but_export_still_completes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("top.txt", 1, 0), dir_item("locked", 0)],
    );
    // "locked" は listing を設定しない＝列挙が失敗する。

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
        "1 枝が読めないだけでジョブ全体を失敗にしない"
    );

    let out = outcome.lock().unwrap();
    assert_eq!(out.rows, 2, "top.txt と locked（自身）の 2 行");
    assert_eq!(out.unreadable, 1);
    assert!(dest.exists(), "読めた分の出力は書かれるべき");
}

/// キャンセル済みトークンでは `Err(OperationCancelled)` を返し、`dest` は作られない。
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
        "キャンセル時は出力ファイルを残してはならない"
    );
}

/// **書き出しの途中でキャンセルされたら、残りを書かずに止まり、宛先も一時ファイルも残さない。**
///
/// 以前は整形と書き込みの間にキャンセルを見ておらず、止めても最後まで走って宛先を置き換え、
/// 成功扱いになっていた（PR レビュー指摘）。2 行目の「パス」を作る瞬間にトークンを立て、
/// 3 行目以降が作られないこと・出力フォルダーが空のままであることを見る。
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
        "キャンセル後の行まで作ってはならない"
    );
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        left.is_empty(),
        "宛先も一時ファイルも残してはならない: {left:?}"
    );
}

/// 出力ファイルの中身は `render` の結果と一致する。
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

/// ファイルの作成を拒む ACL のフォルダーへ書き出すと、専用の文言（`WriteAccessDenied`）で
/// 止まる（#2725）。拒否は一時ファイルの作成で出るが、`tempfile` はその os error を
/// `PathError` で包むので、コードで判定する `admin_required_or` では入出力エラーのまま
/// だった。
#[test]
fn access_denied_on_creating_the_temp_file_is_reported_as_write_access_denied() {
    /// 拒否 ACE を外してから tempdir を消させる（`zip_edit/tests.rs` の `DenyAceGuard` と同じく
    /// フォルダー自身の ACE だけを外す。子へ継承する ACE を足すなら子からも外すこと）。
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

    let sid = crate::infrastructure::user_sid::current_user_sid().expect("ユーザー SID");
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
        .expect("icacls の起動に失敗");
    assert!(out.status.success(), "icacls /deny が失敗した");

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let targets = vec![target_for(&fs, file_item("top.txt", 1, 0))];
    let dest = protected.join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);

    match run(&job, &AtomicBool::new(false)) {
        Err(AppError::WriteAccessDenied(p)) => assert_eq!(p, dest.display().to_string()),
        other => panic!("WriteAccessDenied(dest) で止まること: {other:?}"),
    }
}

/// 完了経路は `GenericNoRefresh`（走査して新しい 1 ファイルを作るだけで既存の実体は変えない
/// ので、再列挙する理由が無い）。
#[test]
fn completion_route_uses_the_progress_dialog_without_relisting() {
    assert_eq!(
        file_op::completion_route(file_op::EXPORT_LIST),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

// ---------------------------------------------------------------------------
// フォルダー構造のコピー（#1365）。`ExportListJob::walk_children` と同じ走査規則を、
// ファイルを出さない・相対パスの行を作る形で使う `CopyDirTreeJob`。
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

/// フォルダーだけが、選択フォルダー名から始まる相対パスで、深さ優先・小文字順に並ぶ。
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

/// 名前の大文字小文字は無視して並べ、`..` は出さない。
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

/// 「カレントの配下全体」では起点自身の行を出さず、行は子の名前から始まる。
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
    assert_eq!(out.lines, vec!["sub1", r"sub1\a"], "起点の名前は行に出ない");
}

/// 相対パスは辿った名前の連結で作る。ID ベースの FS（子の `path` が名前の連なりでない）でも
/// 行は表示名の連なりになり、次の階層へは `item.path` で降りる。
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

/// reparse point の子は行だけ出して降りない（列挙を設定しない＝降りたら unreadable が増える）。
/// 起点が reparse point（`descend = false`）のときも同じ。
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
    assert_eq!(out.unreadable, 0, "降りていないので列挙失敗も起きないはず");
}

/// 選んだ起点そのものがジャンクションなら、`descend` が真でも行だけを出して降りない（#1365）。
/// ツリーのノードは reparse 属性を持たないので、ツリーから選んだ起点は常に `descend` が真で
/// 届く——ジョブが起点の実体を引いて確かめないと、リンク先の構造まで丸ごとコピーする。
#[test]
fn copy_dir_tree_does_not_descend_into_a_reparse_root() {
    let link = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    link.set_directory_listing(path("J"), vec![dir_item(r"J\inside", 0)]);
    let (result, out) = run_tree(vec![tree_root(&link, "J", true, true)]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["J"], "リンクの中は出さない");

    // 対照: 実体のフォルダーなら降りる（上の結果が列挙の失敗でないことの確認）。
    let real = Arc::new(MockFileSystem::new(vec![]));
    real.set_directory_listing(path("J"), vec![dir_item(r"J\inside", 0)]);
    real.set_directory_listing(path(r"J\inside"), vec![]);
    let (result, out) = run_tree(vec![tree_root(&real, "J", true, true)]);
    assert!(result.is_ok());
    assert_eq!(out.lines, vec!["J", r"J\inside"]);
}

/// 列挙に失敗した枝は `unreadable` に数えて続行し、他の枝は出る（失敗した枝の行自体は出る）。
#[test]
fn copy_dir_tree_counts_unreadable_branches_and_continues() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        path("T"),
        vec![dir_item(r"T\locked", 0), dir_item(r"T\ok", 0)],
    );
    fs.set_directory_listing(path(r"T\ok"), vec![dir_item(r"T\ok\deep", 0)]);
    fs.set_directory_listing(path(r"T\ok\deep"), vec![]);
    // `locked` は列挙を設定しない＝列挙が失敗する。

    let (result, out) = run_tree(vec![tree_root(&fs, "T", true, true)]);
    assert!(
        result.is_ok(),
        "1 枝が読めないだけでジョブ全体を失敗にしない"
    );
    assert_eq!(
        out.lines,
        vec!["T", r"T\locked", r"T\ok", r"T\ok\deep"],
        "他の枝は出る"
    );
    assert_eq!(out.unreadable, 1);
}

/// キャンセル済みなら `Err(OperationCancelled)` で、結果は書かれない。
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

/// 完了経路は `GenericNoRefresh`（読み取りだけで何も変えない）。
#[test]
fn copy_dir_tree_completion_route_does_not_refresh() {
    assert_eq!(
        file_op::completion_route(file_op::COPY_DIR_TREE),
        file_op::CompletionRoute::GenericNoRefresh
    );
}
