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

fn target_for(fs: &Arc<MockFileSystem>, item: FileItem, display_path: &str) -> ExportTarget {
    let source = if item.is_dir() {
        Some((fs.clone() as Arc<dyn FileSystem>, item.path.clone()))
    } else {
        None
    };
    ExportTarget {
        item,
        item_display_path: display_path.to_string(),
        source,
    }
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
        dest,
        outcome: outcome.clone(),
    }
}

/// 再帰オンでは子孫が親の行の直後に、`join_display_path` で継いだパスで出る。
#[test]
fn recursive_children_are_interleaved_after_their_parent_with_joined_paths() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("top.txt", 1, 0), dir_item("sub", 0)],
    );
    fs.set_directory_listing(path("sub"), vec![file_item(r"sub\deep.txt", 2, 0)]);

    let targets = vec![
        target_for(&fs, file_item("top.txt", 1, 0), "top.txt"),
        target_for(&fs, dir_item("sub", 0), "sub"),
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
            "top.txt,top.txt",
            "sub,sub",
            "deep.txt,sub\\deep.txt",
        ],
        "子は親（sub）の直後に、sub からの結合パスで並ぶべき: {lines:?}"
    );
    assert_eq!(outcome.lock().unwrap().rows, 3);
}

/// 再帰オフでは配下は出ない（トップレベルの行だけ）。
#[test]
fn non_recursive_does_not_descend() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(ROOT), vec![file_item("top.txt", 1, 0)]);
    let targets = vec![target_for(&fs, dir_item("sub", 0), "sub")];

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
    let targets = vec![target_for(&fs, junction, "junction")];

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
        target_for(&fs, file_item("top.txt", 1, 0), "top.txt"),
        target_for(&fs, dir_item("locked", 0), "locked"),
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
    let targets = vec![target_for(&fs, file_item("top.txt", 1, 0), "top.txt")];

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

/// 出力ファイルの中身は `render` の結果と一致する。
#[test]
fn output_file_matches_render_result() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let item = file_item("top.txt", 1, 0);
    let targets = vec![target_for(&fs, item.clone(), "top.txt")];

    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
    let job = export_job(targets, dest.clone(), &outcome, false);
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let expected = render(
        &[ExportRow::from_item(&item, "top.txt".to_string())],
        &job.options,
    );
    let actual = std::fs::read(&dest).unwrap();
    assert_eq!(actual, expected);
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
