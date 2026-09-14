//! リンク作成ジョブ（`CreateLinksJob`, #1342）。
//!
//! `LinkMode` → `LinkKind` の落とし方・衝突解決（`ConflictResolver`）・キャンセル・実績
//! （`TransferUndoInfo`）が、投入口（`request_create_links`）からジョブを通って FS の
//! `create_link` まで正しく届くかを確かめる。

use super::super::*;
use crate::domain::job_ui::OverwriteChoice;
use crate::domain::link::{LinkKind, LinkMode};
use crate::domain::timestamp_tolerance::TimestampTolerance;
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem,
};
use std::path::PathBuf;
use std::sync::Arc;

/// `(path, name)` の列から `TransferSource` を組む。全項目が同一 FS。
fn sources(fs: &Arc<MockFileSystem>, paths: &[(&str, &str)]) -> Vec<TransferSource> {
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let (ps, names): (Vec<PathBuf>, Vec<String>) = paths
        .iter()
        .map(|(p, n)| (PathBuf::from(p), n.to_string()))
        .unzip();
    TransferSource::all_from(ps, names, &fs_dyn)
}

/// `JobManager` を固定の上書き選択の UI 委譲で組み立てる。衝突が起きないテストでは
/// `choice` は一度も読まれない。
fn manager(choice: OverwriteChoice) -> (JobManager, Arc<CapturingFileOperationNotifier>) {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let ui: Arc<dyn crate::domain::job_ui::JobUiDelegate> = Arc::new(FixedChoiceDelegate(choice));
    let mgr = JobManager::new_with_ui_delegate(
        notifier.clone(),
        ui,
        Arc::new(NoopListDirectoryNotifier),
        Arc::new(NoopTreeExpansionNotifier),
        Arc::new(NoopRoleResolvedNotifier),
        Arc::new(NoopSortDoneNotifier),
        Arc::new(NoopPreviewReadyNotifier),
        Arc::new(NoopShortcutResolvedNotifier),
        Arc::new(NoopDuplicateNameResolvedNotifier),
        Arc::new(NoopFolderSizeNotifier),
    );
    (mgr, notifier)
}

/// `CallLog::CreateLink` だけを、記録された順のまま抜き出す。
fn create_link_calls(calls: &[CallLog]) -> Vec<&CallLog> {
    calls
        .iter()
        .filter(|c| matches!(c, CallLog::CreateLink(..)))
        .collect()
}

#[test]
fn hard_or_junction_mode_dispatches_by_kind() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![
            &CallLog::CreateLink(
                PathBuf::from("C:\\dst"),
                "a.txt".to_string(),
                PathBuf::from("C:\\src\\a.txt"),
                LinkKind::Hard,
            ),
            &CallLog::CreateLink(
                PathBuf::from("C:\\dst"),
                "dir".to_string(),
                PathBuf::from("C:\\src\\dir"),
                LinkKind::Junction,
            ),
        ],
        "ファイルは Hard・フォルダーは Junction へ、この順で届くこと"
    );

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Ok(()))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert_eq!(
        info.items,
        vec![
            (
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt")
            ),
            (PathBuf::from("C:\\src\\dir"), PathBuf::from("C:\\dst\\dir")),
        ]
    );
    assert!(info.clean);
    assert!(!info.overwrote);
}

#[test]
fn symbolic_mode_carries_the_relative_flag() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: true },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "a.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Symbolic { relative: true },
        )]
    );
}

#[test]
fn a_dest_name_overrides_the_source_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items: Vec<TransferSource> = sources(&fs, &[("C:\\src\\a.txt", "a.txt")])
        .into_iter()
        .map(|s| s.with_new_name("renamed.txt").expect("生成可能な名前"))
        .collect();

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "renamed.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Hard,
        )]
    );
}

#[test]
fn a_conflict_asks_the_resolver_and_keep_both_renames() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::KeepBoth);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "a~1.txt".to_string(),
            PathBuf::from("C:\\src\\a.txt"),
            LinkKind::Hard,
        )]
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert!(info.clean);
}

#[test]
fn skip_leaves_the_item_out_of_the_undo_info() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Skip);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "b.txt".to_string(),
            PathBuf::from("C:\\src\\b.txt"),
            LinkKind::Hard,
        )],
        "衝突した a.txt はスキップされ、b.txt だけ作られること"
    );

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Ok(()))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert_eq!(info.items.len(), 1);
    assert!(info.clean);
}

#[test]
fn cancel_stops_and_still_reports_created_items() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // b.txt（非衝突）が先、a.txt（衝突 → Cancel）が後。
    let items = sources(
        &fs,
        &[("C:\\src\\b.txt", "b.txt"), ("C:\\src\\a.txt", "a.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let links = create_link_calls(&calls);
    assert_eq!(
        links,
        vec![&CallLog::CreateLink(
            PathBuf::from("C:\\dst"),
            "b.txt".to_string(),
            PathBuf::from("C:\\src\\b.txt"),
            LinkKind::Hard,
        )]
    );

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions.last().map(|(op, res)| (*op, res.clone())),
        Some((
            file_op::CREATE_LINKS,
            Err(crate::domain::error::AppError::OperationCancelled.to_string())
        ))
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert_eq!(info.items.len(), 1);
    assert!(!info.clean);
}

#[test]
fn an_overwrite_replaces_the_file_and_marks_the_undo_info_unclean() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let delete_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::DeleteItemsPermanently(_)))
        .expect("既存を消す DeleteItemsPermanently が呼ばれること");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink が呼ばれること");
    assert!(
        delete_index < link_index,
        "既存の削除が CreateLink より前に呼ばれること"
    );
    assert_eq!(
        calls[delete_index],
        CallLog::DeleteItemsPermanently(vec![PathBuf::from("C:\\dst\\a.txt")])
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert!(info.overwrote);
    assert!(!info.clean);
}

#[test]
fn an_overwrite_of_a_directory_uses_remove_empty_dir() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\dir"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\dst\\dir"));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    let items = sources(&fs, &[("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let remove_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RemoveEmptyDir(_)))
        .expect("RemoveEmptyDir が呼ばれること（DeleteItemsPermanently ではない）");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink が呼ばれること");
    assert!(remove_index < link_index);
    assert_eq!(
        calls[remove_index],
        CallLog::RemoveEmptyDir(PathBuf::from("C:\\dst\\dir"))
    );
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "フォルダーの上書きは DeleteItemsPermanently を経由しないこと"
    );
}

/// **中身のあるフォルダーは「上書き」でも消さない**（PR レビュー指摘）。
///
/// 上書きの置き換えは実フォルダーを `remove_empty_dir` に任せるので、空でなければそこで
/// 失敗し、リンクは作られず、フォルダーも残る。ここを「失敗を握りつぶして続行」や
/// 「恒久削除へ倒す」に変えると、リンク 1 本のために木が丸ごと消える。
#[test]
fn an_overwrite_of_a_nonempty_directory_fails_without_deleting_it() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\dir"]));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\dst\\dir"));
    fs.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\src\\dir"));
    fs.set_nonempty_dir(PathBuf::from("C:\\dst\\dir"));
    let items = sources(&fs, &[("C:\\src\\dir", "dir")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(
        calls.iter().any(
            |c| matches!(c, CallLog::RemoveEmptyDir(p) if p == &PathBuf::from("C:\\dst\\dir"))
        ),
        "空でないフォルダーでも消そうとするのは remove_empty_dir（そこで失敗する）: {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| matches!(c, CallLog::CreateLink(..))),
        "置き換えに失敗したのにリンクを作っている: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "中身のあるフォルダーを恒久削除へ倒している: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((op, Err(_))) if *op == file_op::CREATE_LINKS),
        "完了通知は Err であるべき: {completions:?}"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("実績は成否に関わらず載る");
    assert!(info.items.is_empty(), "作れたリンクは 0 件");
    assert!(!info.clean);
}

#[test]
fn an_fs_without_link_support_fails_with_unsupported() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    *fs.link_creation_supported.lock().unwrap() = false;
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(!calls.iter().any(|c| matches!(c, CallLog::CreateLink(..))));

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Err(_))) if *op == file_op::CREATE_LINKS
    ));
}

#[test]
fn a_failing_create_link_stops_and_keeps_the_created_ones() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.errors.lock().unwrap().insert(
        PathBuf::from("C:\\src\\b.txt"),
        "mock create_link failure".to_string(),
    );
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Cancel);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(matches!(
        completions.last(),
        Some((op, Err(_))) if *op == file_op::CREATE_LINKS
    ));

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert_eq!(info.items.len(), 1);
    assert!(!info.clean);
}
