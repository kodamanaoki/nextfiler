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
        Arc::new(crate::application::archive_password::ArchivePassword::new()),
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

/// 上書きの置き換えは **退避 → 作成 → 退避の削除** の順（PR#2095 レビュー P1）。
///
/// 先に既存を消す順序だと、`create_link` の失敗（特権不足・別ボリューム・I/O）で
/// 「上書きを選んだだけで既存が消え、宛先に何も残らない」。ここでは呼び出し順そのものを
/// 固定する。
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
    let rename_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .expect("既存を一時名へ退避する改名が呼ばれること");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink が呼ばれること");
    let delete_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
        .expect("退避を消す DeletePermanentlyWithoutElevation が呼ばれること");
    assert!(
        rename_index < link_index && link_index < delete_index,
        "退避 → 作成 → 退避の削除 の順であること: {calls:?}"
    );
    assert_eq!(
        calls[rename_index],
        CallLog::RenameWithoutElevation(
            PathBuf::from("C:\\dst\\a.txt"),
            "a.txt.replaced".to_string()
        )
    );
    assert_eq!(
        calls[delete_index],
        CallLog::DeletePermanentlyWithoutElevation(vec![PathBuf::from("C:\\dst\\a.txt.replaced")]),
        "消すのは退避した側で、作ったリンクではない"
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

/// リンクの作成に失敗したら、退避した既存を元の名前へ戻す（PR#2095 レビュー P1）。
#[test]
fn a_failed_replacement_restores_the_existing_item() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    fs.errors.lock().unwrap().insert(
        PathBuf::from("C:\\src\\a.txt"),
        "privilege not held".to_string(),
    );
    let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    let renames: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .collect();
    assert_eq!(
        renames,
        vec![
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\a.txt"),
                "a.txt.replaced".to_string()
            ),
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\a.txt.replaced"),
                "a.txt".to_string()
            ),
        ],
        "退避してから元の名前へ戻すこと: {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(_)
                | CallLog::DeletePermanentlyWithoutElevation(_)
                | CallLog::RemoveEmptyDir(_)
        )),
        "作成に失敗したのに何かを消している: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    match completions.last() {
        Some((_, Err(message))) => assert!(
            message.contains("privilege not held") && !message.starts_with("Could not put"),
            "戻せたなら元の失敗をそのまま返す（包まない）: {message}"
        ),
        other => panic!("失敗で終わること: {other:?}"),
    }
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("実績は成否に関わらず載る");
    assert!(info.items.is_empty());
    assert!(!info.overwrote, "置き換えていないので上書きにも数えない");
}

/// 戻しが失敗したら、既存が**どの名前で残っているか**を元の失敗に添えて返す（#2359）。
///
/// 以前は戻しの失敗をログにしか出さず、利用者に届くのは元の失敗（作成の失敗・既存を消せない）
/// だけだった——自分のファイルが `a.txt.replaced` に変わったことを知る手段が無い。巻き戻しの
/// 入口 2 つ（作成の失敗・既存を消せない）の両方で測る。
#[test]
fn a_failed_restore_reports_where_the_existing_was_kept() {
    for remove_fails in [false, true] {
        let (existing, backup) = if remove_fails {
            ("C:\\dst\\dir", "C:\\dst\\dir.replaced")
        } else {
            ("C:\\dst\\a.txt", "C:\\dst\\a.txt.replaced")
        };
        let fs = Arc::new(MockFileSystem::new(vec![existing]));
        let items = if remove_fails {
            fs.dir_paths.lock().unwrap().push(PathBuf::from(existing));
            fs.dir_paths
                .lock()
                .unwrap()
                .push(PathBuf::from("C:\\src\\dir"));
            // 作成は通り、退避を消す段で失敗させる（空でないフォルダー）。
            fs.set_nonempty_dir(PathBuf::from(backup));
            sources(&fs, &[("C:\\src\\dir", "dir")])
        } else {
            fs.errors.lock().unwrap().insert(
                PathBuf::from("C:\\src\\a.txt"),
                "privilege not held".to_string(),
            );
            sources(&fs, &[("C:\\src\\a.txt", "a.txt")])
        };
        // 戻しの改名（退避名 → 元の名前）を失敗させる。
        fs.errors
            .lock()
            .unwrap()
            .insert(PathBuf::from(backup), "name is taken".to_string());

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

        let completions = notifier.completions.lock().unwrap();
        let message = match completions.last() {
            Some((_, Err(message))) => message.clone(),
            other => panic!("失敗で終わること（remove_fails={remove_fails}）: {other:?}"),
        };
        let expected = if remove_fails {
            "Could not put dir back; it was kept as dir.replaced"
        } else {
            "Could not put a.txt back; it was kept as a.txt.replaced: "
        };
        assert!(
            message.starts_with(expected),
            "既存が残った名前を知らせること（remove_fails={remove_fails}）: {message}"
        );
        let cause = if remove_fails {
            "not empty"
        } else {
            "privilege not held"
        };
        assert!(
            message.contains(cause),
            "元の失敗も落とさない（remove_fails={remove_fails}）: {message}"
        );
    }
}

/// 巻き戻しで作ったリンクを消せなかったら、そのリンクを**失敗でも実績に載せる**（#2362）。
///
/// 既存を消せず（使用中）、作ったリンクも消せない（作成はできるが削除できない ACL。実測は
/// `elevation_probe::probe_link_replace_both_deletes_fail`）と、リンクは元の名前に残る。以前は
/// 戻り値が 1 つでこのリンクを呼び出し側へ返せず、Undo できないリンクが手元に残った。
/// 逆向き（載せてはいけないものを載せる）も同じテストで測る:
///
/// - リンクは消せたが戻せなかった: 元の名前にリンクは無い。
/// - リンクの削除は `Err` だったが戻せた: 削除の `Err` は消えていないことを意味しない
///   （シェルの失敗は残存の確認より先に返る）。戻せたならその名前にあるのは**利用者の既存**で、
///   載せると Undo が既存をごみ箱へ送る（セルフレビュー M1）。
#[test]
fn a_link_left_by_a_failed_rollback_is_recorded_for_undo() {
    for (link_removal_fails, restore_fails) in [(true, true), (false, true), (true, false)] {
        let label =
            format!("link_removal_fails={link_removal_fails}, restore_fails={restore_fails}");
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        let backup = PathBuf::from("C:\\dst\\a.txt.replaced");
        if restore_fails {
            // 退避の削除と戻しの改名を両方失敗させる。モックは名前の占有を模さないので、
            // リンクが元の名前を塞いで戻しが失敗するのもこの仕込みで表す。
            fs.set_error(backup, "in use".to_string());
        } else {
            // 退避の削除だけを失敗させ、戻しは通す。
            fs.set_permanent_delete_error(backup, "in use".to_string());
        }
        if link_removal_fails {
            fs.set_permanent_delete_error(
                PathBuf::from("C:\\dst\\a.txt"),
                "access denied".to_string(),
            );
        }
        // 残ったリンクは作成直後の控えと照合してから載せる（照合は
        // `a_surviving_link_is_matched_against_what_was_created`）。ここでは同じリンクが残った形。
        {
            use crate::tests::mocks::GetItemStep::Created;
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
            fs.script_get_item(
                PathBuf::from("C:\\dst\\a.txt"),
                vec![Created(at), Created(at), Created(at)],
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let completions = notifier.completions.lock().unwrap();
        match completions.last() {
            Some((_, Err(message))) => {
                assert_eq!(
                    message.starts_with("Could not put a.txt back; it was kept as a.txt.replaced"),
                    restore_fails,
                    "戻せなかったときだけ既存が残った名前を知らせること（{label}）: {message}"
                );
                // 実績に載せたときだけ、元の名前にリンクが残っていることと消せなかった理由を
                // 文言にも添える（#2365）。載せないのに「元に戻すで消せる」と書かない。
                let left = link_removal_fails && restore_fails;
                assert_eq!(
                    message.contains("the created link is left under the original name"),
                    left,
                    "リンクの残存は実績に載せたときだけ知らせること（{label}）: {message}"
                );
                assert_eq!(
                    message.contains("access denied"),
                    left,
                    "リンクを消せなかった理由も添えること（{label}）: {message}"
                );
            }
            other => panic!("失敗で終わること（{label}）: {other:?}"),
        }
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .last()
            .cloned()
            .flatten()
            .expect("実績は成否に関わらず載る");
        let expected: Vec<(PathBuf, PathBuf)> = if link_removal_fails && restore_fails {
            vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(
            info.items, expected,
            "残ったリンクだけを実績に載せること（{label}）"
        );
        assert!(
            !info.overwrote,
            "既存は一時名で残っているので上書きに数えない"
        );
        assert!(!info.clean);
    }
}

/// 先の項目で置き換えが成功したジョブでも、後の項目で残ったリンクは**「元に戻すで消せる」と
/// 書く**（#2380。#2365 では Undo の記録ごと `Opaque` になるため約束しなかった）。
///
/// 履歴は置き換えたリンク（`links.overwritten` の a.txt）だけを記録から外し
/// （`undo_controller::build_link_record`）、残ったリンク（b.txt）は Undo で消せる。
/// 置き換えたリンクの一覧に残ったリンクは入らない。
#[test]
fn a_left_link_is_promised_to_undo_even_after_an_earlier_replacement() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dst\\a.txt",
        "C:\\dst\\b.txt",
    ]));
    // a.txt は置き換えが通る。b.txt は退避の削除・戻し・リンクの撤去がすべて失敗する。
    fs.set_error(
        PathBuf::from("C:\\dst\\b.txt.replaced"),
        "in use".to_string(),
    );
    fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\b.txt"), "access denied".to_string());
    {
        use crate::tests::mocks::GetItemStep::Created;
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
        fs.script_get_item(
            PathBuf::from("C:\\dst\\b.txt"),
            vec![Created(at), Created(at), Created(at)],
        );
    }
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    let message = match completions.last() {
        Some((_, Err(message))) => message.clone(),
        other => panic!("失敗で終わること: {other:?}"),
    };
    assert!(
        message.starts_with("Could not put b.txt back; it was kept as b.txt.replaced")
            && message.contains("the created link is left under the original name")
            && message.contains("access denied"),
        "リンクの残存と理由は知らせること: {message}"
    );
    assert!(
        message.contains("undo removes it"),
        "残ったリンクは履歴に載るので元に戻すで消せると約束すること: {message}"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .cloned()
        .flatten()
        .expect("実績は成否に関わらず載る");
    assert!(info.overwrote, "前提: 先の項目で上書きが起きている");
    assert_eq!(info.items.len(), 2, "前提: 残ったリンクも実績には載る");
    assert_eq!(
        info.links.overwritten,
        vec![PathBuf::from("C:\\dst\\a.txt")],
        "置き換えたリンクだけが overwritten（残ったリンクは含まない）"
    );
}

/// 置き換えたリンクだけが `links.overwritten` に載り、新規に作ったリンクは載らない（#2380）。
#[test]
fn a_mixed_job_reports_only_the_replaced_links_as_overwritten() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(
        &fs,
        &[("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")],
    );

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

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert_eq!(info.items.len(), 2);
    assert!(info.overwrote);
    assert_eq!(
        info.links.overwritten,
        vec![PathBuf::from("C:\\dst\\a.txt")],
        "置き換えた a.txt だけ。新規の b.txt は含まない"
    );
}

/// 同名の出所を 2 つ選び、2 つ目がこのジョブ自身の作ったリンクを置き換えても、戻せない上書きには
/// 数えない（#2380）。失ったのは自分の作ったリンクだけで、今あるリンクを消せば元に戻る。
#[test]
fn replacing_a_link_made_by_the_same_job_is_not_reported_as_overwritten() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    // モックの `create_link` は項目を足さず 2 つ目が衝突しないので、実 FS で測る。
    let dir = tempfile::tempdir().expect("temp dir");
    let (src1, src2, dst_dir) = (
        dir.path().join("src1"),
        dir.path().join("src2"),
        dir.path().join("dst"),
    );
    for d in [&src1, &src2, &dst_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(src1.join("a.txt"), b"one").unwrap();
    std::fs::write(src2.join("a.txt"), b"two").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(
        vec![src1.join("a.txt"), src2.join("a.txt")],
        vec!["a.txt".to_string(), "a.txt".to_string()],
        &fs,
    );
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);
    assert_eq!(
        std::fs::read(dst_dir.join("a.txt")).unwrap(),
        b"two",
        "前提: 2 つ目のリンクが 1 つ目を置き換えている"
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .last()
        .unwrap()
        .as_ref()
        .expect("実績が書かれていること");
    assert!(
        info.overwrote,
        "前提: 2 つ目は 1 つ目のリンクを置き換えている"
    );
    assert_eq!(info.items.len(), 2);
    assert!(
        info.links.overwritten.is_empty(),
        "自分のリンクの置き換えは上書きに数えない: {:?}",
        info.links.overwritten
    );
}

/// Redo で残ったリンクも**「元に戻すで消せる」とは書かない**（#2365、PR#2378 レビュー P2）。
///
/// 失敗した Redo は記録を redo 側へ戻すだけで（`undo_controller::split_history_outcome`）、
/// 残ったリンクは Undo 履歴に載らない。上書きが起きていない 1 件目でも同じ。
/// 同じ仕込みの通常の作成では約束すること（対照）も測る。
#[test]
fn a_left_link_from_a_failed_redo_is_not_promised_to_undo() {
    for redo in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        fs.set_error(
            PathBuf::from("C:\\dst\\a.txt.replaced"),
            "in use".to_string(),
        );
        fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\a.txt"), "access denied".to_string());
        {
            use crate::tests::mocks::GetItemStep::Created;
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
            fs.script_get_item(
                PathBuf::from("C:\\dst\\a.txt"),
                vec![Created(at), Created(at), Created(at)],
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        let mode = LinkMode::Symbolic { relative: false };
        if redo {
            mgr.request_redo_create_links(items, PathBuf::from("C:\\dst"), dest_fs, mode);
        } else {
            mgr.request_create_links(
                items,
                PathBuf::from("C:\\dst"),
                dest_fs,
                mode,
                None,
                TimestampTolerance::default(),
            );
        }
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let completions = notifier.completions.lock().unwrap();
        let message = match completions.last() {
            Some((_, Err(message))) => message.clone(),
            other => panic!("失敗で終わること（redo={redo}）: {other:?}"),
        };
        assert!(
            message.contains("the created link is left under the original name"),
            "リンクの残存は知らせること（redo={redo}）: {message}"
        );
        assert_eq!(
            message.contains("undo removes it"),
            !redo,
            "Undo を約束するのは履歴に載る通常の作成だけ（redo={redo}）: {message}"
        );
    }
}

/// 撤去も戻しも失敗したとき、元の名前にあるものが**作ったリンク自身か**を作成直後の控えと
/// 照合してから実績に載せる（#2362、PR#2364 レビュー P2×2）。
///
/// - 別の項目に入れ替わっていた（削除の `Err` でも実は消えていて、他のプロセスが同じ名前で
///   作った）→ 載せない。載せると Undo が他人の項目をごみ箱へ送る。
/// - 確かに無い → 載せない。
/// - 照会が失敗した（SMB の途絶など）→ 作成直後の控えがあれば**載せる**（#2369）。控えを
///   `links.identities` に運び、Undo 時に再照合する。文言は「残っている可能性」。
/// - 控えが取れなかった × 照会失敗 → 同一性を示せないので**載せない**（PR#2364 再レビュー）。
///   Undo は記録したパスを再照合しないので、控えなしを載せると同名の別項目への入れ替わりで
///   他人の項目を消す。
/// - 控えなし × 別項目への入れ替わり（再レビューの名指し）も載せない。
#[test]
fn a_surviving_link_is_matched_against_what_was_created() {
    use crate::tests::mocks::GetItemStep::{Created, Fail, NotFound};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    // `C:\dst\a.txt` への `get_item` は 3 回: 衝突確認の既存・作成直後の控え・撤去失敗後の照合。
    // 記録の形: `None` は載せない、`Some(true)` は照合できて載せる、`Some(false)` は判定不能だが
    // 控えがあるので載せる（#2369）。
    let cases = [
        (
            "同じリンク",
            vec![Created(at(1)), Created(at(2)), Created(at(2))],
            Some(true),
        ),
        (
            "入れ替わった",
            vec![Created(at(1)), Created(at(2)), Created(at(3))],
            None,
        ),
        (
            "確かに無い",
            vec![Created(at(1)), Created(at(2)), NotFound],
            None,
        ),
        (
            "照会が失敗",
            vec![Created(at(1)), Created(at(2)), Fail("network".into())],
            Some(false),
        ),
        (
            "控えが無い × 照会が失敗",
            vec![
                Created(at(1)),
                Fail("network".into()),
                Fail("network".into()),
            ],
            None,
        ),
        (
            "控えが無い × 別項目に入れ替わった",
            vec![Created(at(1)), Fail("network".into()), Created(at(3))],
            None,
        ),
        (
            // 2 回目以降は仕込みが尽きて既定の項目（作成・更新日時とも無し）になる。日時の
            // 無い項目どうしは一致して見えても同一性の根拠にならない。
            "控えにも今の項目にも日時が無い",
            vec![Created(at(1))],
            None,
        ),
    ];
    for (label, steps, recorded) in cases {
        let identity_at_2 = {
            let probe = MockFileSystem::new(vec![]);
            probe.script_get_item(PathBuf::from("C:\\dst\\a.txt"), vec![Created(at(2))]);
            crate::domain::link::LinkIdentity::of(
                &probe.get_item(&PathBuf::from("C:\\dst\\a.txt")).unwrap(),
            )
            .expect("日時のある項目から控えが取れる")
        };
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        fs.set_error(
            PathBuf::from("C:\\dst\\a.txt.replaced"),
            "in use".to_string(),
        );
        fs.set_permanent_delete_error(PathBuf::from("C:\\dst\\a.txt"), "access denied".to_string());
        fs.script_get_item(PathBuf::from("C:\\dst\\a.txt"), steps);
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let remaining = fs
            .get_item_script
            .lock()
            .unwrap()
            .get(&PathBuf::from("C:\\dst\\a.txt"))
            .map_or(0, |q| q.len());
        assert_eq!(remaining, 0, "仕込んだ照会がすべて使われること（{label}）");
        // 文言のリンク残存は実績と同じ条件で出す（#2365）。照合できず載せなかったリンクを
        // 「元に戻すで消せる」と書くと、利用者は消せない Undo を探すことになる。
        match notifier.completions.lock().unwrap().last() {
            Some((_, Err(message))) => {
                assert_eq!(
                    message.contains("the created link is left under the original name"),
                    recorded == Some(true),
                    "{label}: {message}"
                );
                assert_eq!(
                    message.contains("the created link may be left under the original name"),
                    recorded == Some(false),
                    "{label}: {message}"
                );
            }
            other => panic!("失敗で終わること（{label}）: {other:?}"),
        }
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .last()
            .cloned()
            .flatten()
            .expect("実績は成否に関わらず載る");
        let expected: Vec<(PathBuf, PathBuf)> = if recorded.is_some() {
            vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(info.items, expected, "{label}");
        let expected_identities: std::collections::HashMap<_, _> = if recorded.is_some() {
            [(PathBuf::from("C:\\dst\\a.txt"), identity_at_2)].into()
        } else {
            std::collections::HashMap::new()
        };
        assert_eq!(info.links.identities, expected_identities, "{label}");
    }
}

/// 同名の出所で同じパスのリンクを作り直し、後のリンクの控えが取れなかったときは、先のリンクの
/// 控えを残さない（#2380、PR#2400 P2）。残すと Undo の照合が今あるリンクを「入れ替わった」と
/// 判定し、消さずに履歴から外す。
#[test]
fn a_later_link_without_identity_drops_the_earlier_identity_of_the_same_path() {
    use crate::tests::mocks::GetItemStep::{Created, Fail};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);

    // モックの `create_link` は項目を足さないので、2 つ目も衝突させるために a.txt を既存に置く。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // 1 つ目: 衝突確認の既存・作成直後の控え。2 つ目: 衝突確認の既存（1 つ目のリンク）・控えの失敗。
    fs.script_get_item(
        PathBuf::from("C:\\dst\\a.txt"),
        vec![
            Created(at(1)),
            Created(at(2)),
            Created(at(2)),
            Fail("network".into()),
        ],
    );
    let items = sources(
        &fs,
        &[("C:\\src1\\a.txt", "a.txt"), ("C:\\src2\\a.txt", "a.txt")],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos.last().cloned().flatten().expect("実績が載る");
    assert_eq!(info.items.len(), 2, "前提: 2 つとも作れている");
    assert!(
        !info
            .links
            .identities
            .contains_key(&PathBuf::from("C:\\dst\\a.txt")),
        "後のリンクの控えが取れなければ、先のリンクの控えも残さない: {:?}",
        info.links.identities
    );
}

/// 作ったリンクは、Fresh でも Replace の成功でも、作成直後の控えを実績（`links.identities`）で
/// 運ぶ（#2369）。控えが取れなかったリンクはキーが無い（Undo 時に同一性を確かめられない）。
#[test]
fn created_links_carry_their_identity() {
    use crate::tests::mocks::GetItemStep::{Created, Fail};
    use std::time::{Duration, SystemTime};
    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let identity = |path: &str, t: SystemTime| {
        let probe = MockFileSystem::new(vec![]);
        probe.script_get_item(PathBuf::from(path), vec![Created(t)]);
        crate::domain::link::LinkIdentity::of(&probe.get_item(&PathBuf::from(path)).unwrap())
            .expect("日時のある項目から控えが取れる")
    };

    // a.txt は既存あり（Replace・成功）、b.txt は無い（Fresh）、c.txt は無い（Fresh・控えが取れない）。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    // a.txt: 衝突確認の既存・作成直後の控え。
    fs.script_get_item(
        PathBuf::from("C:\\dst\\a.txt"),
        vec![Created(at(1)), Created(at(2))],
    );
    fs.script_get_item(PathBuf::from("C:\\dst\\b.txt"), vec![Created(at(3))]);
    fs.script_get_item(
        PathBuf::from("C:\\dst\\c.txt"),
        vec![Fail("network".into())],
    );
    let items = sources(
        &fs,
        &[
            ("C:\\src\\a.txt", "a.txt"),
            ("C:\\src\\b.txt", "b.txt"),
            ("C:\\src\\c.txt", "c.txt"),
        ],
    );

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos.last().cloned().flatten().expect("実績が載る");
    assert_eq!(info.items.len(), 3);
    let expected: std::collections::HashMap<_, _> = [
        (
            PathBuf::from("C:\\dst\\a.txt"),
            identity("C:\\dst\\a.txt", at(2)),
        ),
        (
            PathBuf::from("C:\\dst\\b.txt"),
            identity("C:\\dst\\b.txt", at(3)),
        ),
    ]
    .into();
    assert_eq!(info.links.identities, expected);
    assert!(info.links.settled.is_empty());
}

/// 置き換えの退避と戻しは**昇格の UI を出しうる改名（`rename`）を使わない**（#2347）。
///
/// リンクの作成は昇格できないので、ローカル FS の `rename`（シェル経由）で退避すると、管理者の
/// 権限が要る場所では確認と UAC を退避と戻しで 2 回出したうえで作成が失敗する。成功する回
/// （退避 → 作成 → 削除）と作成が失敗する回（退避 → 作成 → 戻し）の両方で測る。
#[test]
fn a_replacement_never_goes_through_the_elevating_rename() {
    for fail_create in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        if fail_create {
            fs.errors
                .lock()
                .unwrap()
                .insert(PathBuf::from("C:\\src\\a.txt"), "access denied".to_string());
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let calls = fs.get_calls();
        let unelevated = calls
            .iter()
            .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
            .count();
        assert_eq!(
            unelevated,
            if fail_create { 2 } else { 1 },
            "退避（と失敗時の戻し）は昇格しない改名で行う（fail_create={fail_create}）: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| matches!(c, CallLog::Rename(..))),
            "昇格の UI を出しうる改名を使っている（fail_create={fail_create}）: {calls:?}"
        );
    }
}

/// 置き換えの退避の削除と巻き戻しのリンク撤去は**昇格しうる恒久削除（`delete_items_permanently`）
/// を使わない**（#2368）。
///
/// ローカル FS の `delete_items_permanently` は、アクセス拒否で残った項目を昇格確認（UAC）つきで
/// 再試行する（#1450）。リンクの作成は昇格できないので、ここで承認させても意味が無い。成功する回
/// （退避の削除が 1 回）と退避の削除が失敗する回（退避の削除 → 作ったリンクの撤去の 2 回）の
/// 両方で測る。
#[test]
fn a_replacement_never_goes_through_the_elevating_delete() {
    for fail_backup_delete in [false, true] {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
        if fail_backup_delete {
            fs.set_permanent_delete_error(
                PathBuf::from("C:\\dst\\a.txt.replaced"),
                "in use".to_string(),
            );
        }
        let items = sources(&fs, &[("C:\\src\\a.txt", "a.txt")]);

        let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
        let dest_fs: Arc<dyn FileSystem> = fs.clone();
        mgr.request_create_links(
            items,
            PathBuf::from("C:\\dst"),
            dest_fs,
            LinkMode::Symbolic { relative: false },
            None,
            TimestampTolerance::default(),
        );
        notifier.wait_for_completion(file_op::CREATE_LINKS);

        let calls = fs.get_calls();
        let unelevated = calls
            .iter()
            .filter(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
            .count();
        assert_eq!(
            unelevated,
            if fail_backup_delete { 2 } else { 1 },
            "退避の削除（と失敗時のリンクの撤去）は昇格しない削除で行う（fail_backup_delete={fail_backup_delete}）: {calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
            "昇格の UI を出しうる恒久削除を使っている（fail_backup_delete={fail_backup_delete}）: {calls:?}"
        );
    }
}

/// 既存がリンク先そのものなら「上書き」を断る（PR#2095 レビュー P1）。
///
/// 1 ペインの宛先初期値は出所のフォルダー自身。既定のまま上書きを選ぶと、ハードリンクは元を
/// 消して作成に失敗し、シンボリックリンクは元を自己参照へ置き換える。どちらも元データを失う。
#[test]
fn an_overwrite_onto_the_link_target_itself_is_refused() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    let items = sources(&fs, &[("C:\\dst\\a.txt", "a.txt")]);

    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_create_links(
        items,
        PathBuf::from("C:\\dst"),
        dest_fs,
        LinkMode::Symbolic { relative: false },
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let calls = fs.get_calls();
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::Rename(..)
                | CallLog::RenameWithoutElevation(..)
                | CallLog::CreateLink(..)
                | CallLog::DeleteItemsPermanently(_)
                | CallLog::DeletePermanentlyWithoutElevation(_)
                | CallLog::RemoveEmptyDir(_)
        )),
        "自分自身への上書きで何かに触れている: {calls:?}"
    );
    let completions = notifier.completions.lock().unwrap();
    let (_, result) = completions.last().expect("完了通知");
    let msg = result.as_ref().expect_err("Err で終わること");
    assert!(
        msg.contains("replace the link target"),
        "LinkReplacesSource の理由で断ること: {msg}"
    );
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
    let rename_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .expect("既存を退避する改名が呼ばれること");
    let link_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::CreateLink(..)))
        .expect("CreateLink が呼ばれること");
    let remove_index = calls
        .iter()
        .position(|c| matches!(c, CallLog::RemoveEmptyDir(_)))
        .expect("退避を消す RemoveEmptyDir が呼ばれること（恒久削除ではない）");
    assert!(
        rename_index < link_index && link_index < remove_index,
        "退避 → 作成 → 退避の削除 の順であること: {calls:?}"
    );
    assert_eq!(
        calls[remove_index],
        CallLog::RemoveEmptyDir(PathBuf::from("C:\\dst\\dir.replaced"))
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(_) | CallLog::DeletePermanentlyWithoutElevation(_)
        )),
        "フォルダーの上書きは DeleteItemsPermanently / DeletePermanentlyWithoutElevation を経由しないこと"
    );
}

/// **中身のあるフォルダーは「上書き」でも消さない**（PR レビュー指摘）。
///
/// 上書きの置き換えは実フォルダーを `remove_empty_dir` に任せるので、空でなければそこで
/// 失敗する。失敗したら**作ったリンクを消し、退避を元の名前へ戻す**——宛先は操作前の姿に
/// 戻り、フォルダーの木は残る。ここを「失敗を握りつぶして続行」や「恒久削除へ倒す」に
/// 変えると、リンク 1 本のために木が丸ごと消える。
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
    // 退避後の名前で「空でない」と答えさせる（`remove_empty_dir` は退避先を消しに行く）。
    fs.set_nonempty_dir(PathBuf::from("C:\\dst\\dir.replaced"));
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
            |c| matches!(c, CallLog::RemoveEmptyDir(p) if p == &PathBuf::from("C:\\dst\\dir.replaced"))
        ),
        "退避したフォルダーは remove_empty_dir で消そうとする（そこで失敗する）: {calls:?}"
    );
    // 巻き戻し: 作ったリンクだけを消し、退避を元の名前へ戻す。
    let deletes: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::DeletePermanentlyWithoutElevation(_)))
        .collect();
    assert_eq!(
        deletes,
        vec![&CallLog::DeletePermanentlyWithoutElevation(vec![
            PathBuf::from("C:\\dst\\dir")
        ])],
        "恒久削除の対象は作ったリンク（元の名前に座っている）だけで、退避したフォルダーではない: {calls:?}"
    );
    let renames: Vec<&CallLog> = calls
        .iter()
        .filter(|c| matches!(c, CallLog::RenameWithoutElevation(..)))
        .collect();
    assert_eq!(
        renames,
        vec![
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\dir"),
                "dir.replaced".to_string()
            ),
            &CallLog::RenameWithoutElevation(
                PathBuf::from("C:\\dst\\dir.replaced"),
                "dir".to_string()
            ),
        ],
        "退避してから元の名前へ戻すこと: {calls:?}"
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
    assert!(!info.overwrote, "置き換えていないので上書きにも数えない");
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

/// 本物のローカル FS で「上書き」の置き換えが通ること（退避の改名は直接 API の
/// `MoveFileExW` なので（#2347）、モックでは測れない）。既存の `dst\a.txt` がハードリンクに置き換わり、退避名
/// `a.txt.replaced` は残らず、出所は無傷。
#[test]
fn an_overwrite_on_the_real_local_fs_replaces_the_file_with_a_hard_link() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"source").unwrap();
    std::fs::write(dst_dir.join("a.txt"), b"existing").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items =
        TransferSource::all_from(vec![src_dir.join("a.txt")], vec!["a.txt".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Ok(())))),
        "置き換えが成功すること: {completions:?}"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("a.txt")).unwrap(),
        b"source",
        "宛先はハードリンク（出所と同じ内容）に置き換わる"
    );
    assert!(
        !dst_dir.join("a.txt.replaced").exists(),
        "退避した既存は消えていること"
    );
    assert_eq!(std::fs::read(src_dir.join("a.txt")).unwrap(), b"source");
    let names: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["a.txt".to_string()],
        "宛先には置き換えた 1 件だけ"
    );
}

/// 宛先に `..` を含む打鍵（`dst\..\dst`）でも置き換えが通ること（#2347 セルフレビュー M1）。
///
/// 宛先ダイアログの文字列は正規化されずに `dest_dir` になる。退避の改名（`MoveFileExW`）へ
/// verbatim 形のまま渡すと `..` が解決されず、シェル経由だった以前は通った置き換えが失敗する。
#[test]
fn an_overwrite_into_a_dest_dir_with_dot_dot_replaces_the_file() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"source").unwrap();
    std::fs::write(dst_dir.join("a.txt"), b"existing").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items =
        TransferSource::all_from(vec![src_dir.join("a.txt")], vec!["a.txt".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.join("..").join("dst"),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Ok(())))),
        "置き換えが成功すること: {completions:?}"
    );
    assert_eq!(std::fs::read(dst_dir.join("a.txt")).unwrap(), b"source");
    assert!(!dst_dir.join("a.txt.replaced").exists());
}

/// 本物のローカル FS で**戻し**が通ること（#2347 セルフレビュー low）。
///
/// 中身のあるフォルダーをジャンクションで置き換えようとすると、退避（`MoveFileExW`）→
/// ジャンクション作成 → 退避の `remove_empty_dir` が空でないので失敗 → 作ったジャンクションを
/// 消して退避を元の名前へ戻す（`MoveFileExW`）。フォルダーは元の名前・元の中身で残る。
#[test]
fn a_failed_replacement_on_the_real_local_fs_restores_the_folder() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(src_dir.join("d")).unwrap();
    std::fs::create_dir_all(dst_dir.join("d")).unwrap();
    std::fs::write(dst_dir.join("d").join("child.txt"), b"child").unwrap();

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(vec![src_dir.join("d")], vec!["d".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    assert!(
        matches!(completions.last(), Some((_, Err(_)))),
        "中身のあるフォルダーは置き換えずに失敗すること: {completions:?}"
    );
    let meta = std::fs::symlink_metadata(dst_dir.join("d")).expect("元の名前で残ること");
    assert!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "残っているのは実フォルダー（ジャンクションではない）"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("d").join("child.txt")).unwrap(),
        b"child"
    );
    let names: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["d".to_string()], "退避名は残らない");
}

/// 拒否 ACE を外してから tempdir を消させる。付けたままだと器を消せず後始末が残る。
struct DenyAceGuard {
    dir: PathBuf,
    sid: &'static str,
}

impl Drop for DenyAceGuard {
    fn drop(&mut self) {
        let remove = |p: &std::path::Path| {
            let _ = std::process::Command::new("icacls")
                .args([
                    &*p.to_string_lossy(),
                    "/remove:d",
                    &format!("*{}", self.sid),
                ])
                .output();
        };
        remove(&self.dir);
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                remove(&e.path());
            }
        }
    }
}

/// 巻き戻しの戻し先が埋まっていたら、既存が一時名で残ったことを知らせる（#2359）。
///
/// 実測した経路をそのまま組む: ジャンクションで既存ファイル `j` を「上書き」→ 退避
/// （`j.replaced`）→ 器 `j` を作るが reparse point を書けない（子フォルダーへの書き込みを
/// 拒否）→ 器も消せない（子の DELETE と親の FILE_DELETE_CHILD を拒否）→ 巻き戻しの改名先
/// `j` が器で埋まっている。戻しは上書きしない改名（#2347）なので `AlreadyExists` で失敗し、
/// 既存は `j.replaced` のまま残る。以前は完了通知が「アクセスが拒否されました」だけで、
/// 既存の名前が変わったことはどこにも出なかった（シェル経由の改名だった #2347 以前は、
/// `FOF_RENAMEONCOLLISION` で黙って `j (2)` になっていた）。
#[test]
fn a_junction_residue_does_not_silently_leave_the_existing_renamed() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let sid =
        crate::infrastructure::synced_folders_filesystem::current_user_sid().expect("ユーザー SID");
    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    std::fs::create_dir_all(src_dir.join("j")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(dst_dir.join("j"), b"existing").unwrap();

    let _guard = DenyAceGuard {
        dir: dst_dir.clone(),
        sid,
    };
    let icacls = |spec: String| {
        let out = std::process::Command::new("icacls")
            .args([&*dst_dir.to_string_lossy(), "/deny", &spec])
            .output()
            .expect("icacls の起動に失敗");
        assert!(out.status.success(), "icacls {spec} が失敗した");
    };
    // 以後に作る子フォルダー（＝器）へだけ効く拒否。既存 `j` はファイルなので (CI) の外。
    icacls(format!("*{sid}:(CI)(IO)(WA,WEA,WD,DE)"));
    icacls(format!("*{sid}:(DC)"));

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let items = TransferSource::all_from(vec![src_dir.join("j")], vec!["j".to_string()], &fs);
    let (mgr, notifier) = manager(OverwriteChoice::Overwrite);
    mgr.request_create_links(
        items,
        dst_dir.clone(),
        fs,
        LinkMode::HardOrJunction,
        None,
        TimestampTolerance::default(),
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);

    let completions = notifier.completions.lock().unwrap();
    let message = match completions.last() {
        Some((op, Err(message))) if *op == file_op::CREATE_LINKS => message.clone(),
        other => panic!("置き換えは失敗で終わること: {other:?}"),
    };
    assert!(
        message.starts_with("Could not put j back; it was kept as j.replaced"),
        "既存が一時名で残ったことを知らせること: {message}"
    );
    assert_eq!(
        std::fs::read(dst_dir.join("j.replaced")).unwrap(),
        b"existing",
        "既存の中身は失われていないこと"
    );
}
