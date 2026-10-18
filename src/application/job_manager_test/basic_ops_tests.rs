use super::super::*;
use crate::domain::archive_format::{ArchiveFormat, CompressOptions, CompressionLevel};
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// 全項目が同一 FS の転送項目列（`Arc<MockFileSystem>` をそのまま渡せる薄い包み）。
fn local_sources<F: FileSystem + 'static>(paths: Vec<PathBuf>, fs: &Arc<F>) -> Vec<TransferSource> {
    let fs: Arc<dyn FileSystem> = fs.clone();
    TransferSource::all_from(paths, Vec::new(), &fs)
}

#[test]
fn test_request_create_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p, n) => {
            // 親と名前は**分かれたまま**届く（#1855）。連結して渡すと、フラット id 系では
            // 名前の中の区切りで親 id が壊れる。
            assert_eq!(
                (p.as_path(), n.as_str()),
                (Path::new("C:\\test"), "new_dir")
            );
            assert_eq!(&p.join(n), &target_path);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

/// 作成ジョブは**実際に作られた場所**を完了通知へ載せる（#1412）。
///
/// [`WritableFileSystem::create_dir`](crate::domain::file_system::WritableFileSystem::create_dir)
/// の戻り値は入力と一致するとは限らない——ローカルは正規化後のパス（ドライブ相対 `X:new` →
/// `X:\new`, #958）、id ベースのクラウドは新しく振られた id。その中へ子を入れる側
/// （作成に続けて選択項目を移動する経路）はこの値を親に使うので、載っていないと合成した
/// `{親}/{名前}` へ落ちるしかなくなる。**FS が入力と違う値を返す**ケースで押さえる。
#[test]
fn create_dir_reports_the_path_the_filesystem_actually_created() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // ドライブ相対を渡すと `LocalFileSystem` は絶対パスへ正規化して返す（#958）。モックは
    // 渡されたパスをそのまま返すので、ここでは「入力と同じ」ことだけが確かめられる——
    // 大事なのは**通知に生成物が載ること**そのもの。
    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::CREATE_DIR);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos
        .first()
        .and_then(|u| u.as_ref())
        .expect("生成物が完了通知に載っていない");
    assert_eq!(
        info.items,
        vec![(PathBuf::from("C:\\test"), target_path)],
        "`(親, 生成物の実パス)` の 1 対で載る"
    );
    assert!(!info.changed_any, "作成は削除を伴わない");
}

/// 「すべて元に戻す」は**実績を完了通知へ載せる**（#1784）。
///
/// この経路は pending 文脈を持たないので、履歴に積むかどうかは完了通知の側が決める。そこで
/// `success` を実変更の代理にできない——このコマンドは空のごみ箱でも実行でき、`undelete` は
/// 衝突ダイアログをキャンセルされても `Ok` を返す。**成功したまま実績だけが立たない**回を
/// ここで固定する。
#[test]
fn restore_all_reports_whether_anything_actually_came_back() {
    for restored in [true, false] {
        let shell = MockFileSystem::new(vec![]).shell_actionable();
        let fs = Arc::new(if restored {
            shell
        } else {
            shell.shell_restore_nothing()
        });
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = JobManager::new(notifier.clone());

        service.request_restore_all_items(fs.clone(), None);
        notifier.wait_for_completion(file_op::RESTORE_ITEMS);

        assert!(
            fs.get_calls().contains(&CallLog::RestoreAllItems),
            "restored={restored}: シェルへ届いていない"
        );
        let completions = notifier.completions.lock().unwrap();
        assert!(
            completions[0].1.is_ok(),
            "restored={restored}: どちらの回も成功で返る（だから実績が要る）"
        );
        let undos = notifier.transfer_undos.lock().unwrap();
        let info = undos
            .first()
            .and_then(|u| u.as_ref())
            .expect("restored={restored}: 実績が完了通知に載っていない");
        assert_eq!(
            info.changed_any, restored,
            "restored={restored}: 実変更の印が実績と食い違っている"
        );
        assert!(
            info.items.is_empty(),
            "復元は逆操作を持たない（`Opaque`）ので材料は運ばない"
        );
    }
}

/// 失敗した作成では生成物を載せない（#1412）。載せると、続きの move が存在しない場所へ投げる。
#[test]
fn a_failed_create_dir_reports_no_created_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::CREATE_DIR);

    let undos = notifier.transfer_undos.lock().unwrap();
    assert!(
        undos.first().map(|u| u.is_none()).unwrap_or(true),
        "失敗したのに生成物が載っている"
    );
}

#[test]
fn test_request_create_dir_nested() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\a\\b\\c");
    service.request_create_dir(
        PathBuf::from("C:\\test\\a\\b"),
        "c".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p, n) => assert_eq!(&p.join(n), &target_path),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    // 渡すのは基底名。衝突が無いのでそのまま使われる（#1079）。
    service.request_create_file(
        parent_path.clone(),
        "New File".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_FILE);

    let calls = fs.get_calls();

    // 衝突が無ければ基底名のまま作成される。
    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File");
        }
        _ => panic!("Should not happen"),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CREATE_FILE
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_delete_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items(local_sources(targets.clone(), &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItems(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DELETE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

/// 恒久削除（#862）は `delete_items_permanently` を呼び、完了通知は通常削除と同じ
/// `DELETE_ITEMS` で流す（進捗ダイアログの振り分けを分けないため）。
#[test]
fn test_request_delete_items_permanently() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items_permanently(local_sources(targets.clone(), &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItemsPermanently(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DELETE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_copy_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_copy_items(
        local_sources(srcs.clone(), &fs),
        dst.clone(),
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::COPY_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CopyItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::COPY_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_move_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_move_items(
        local_sources(srcs.clone(), &fs),
        dst.clone(),
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::MOVE_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::MoveItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::MOVE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_rename() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\old.txt");
    let new_name = "new.txt".to_string();
    service.request_rename(
        target.clone(),
        new_name.clone(),
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::RENAME);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::Rename(t, n) => {
            assert_eq!(t, &target);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::RENAME
    );
    assert!(completions[0].1.is_ok());
}

/// #2366: 投入時の意図がそのまま FS の `rename_batch` へ届く（単独・一括とも）。
#[test]
fn test_request_rename_passes_the_intent_to_the_fs() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::{NameEquivalence, RenameIntent};

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_rename(
        PathBuf::from("C:\\d\\dot._x"),
        "dot.".to_string(),
        RenameIntent::RestoreName,
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::RENAME);

    let plan = build_plan(
        &[(PathBuf::from("C:\\d\\old1.txt"), "old1.txt".to_string())],
        &FixedStringReplace::new("old", "new"),
        ExtensionScope::Stem,
        NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    service.request_batch_rename(plan, RenameIntent::RestoreName, fs.clone(), None);
    notifier.wait_for_completion(file_op::BATCH_RENAME);

    assert_eq!(
        fs.rename_batch_intents(),
        vec![RenameIntent::RestoreName, RenameIntent::RestoreName]
    );
}

#[test]
fn test_request_batch_rename() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::NameEquivalence;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let rule = FixedStringReplace::new("old", "new");
    let items = vec![
        (PathBuf::from("C:\\d\\old1.txt"), "old1.txt".to_string()),
        (PathBuf::from("C:\\d\\keep.txt"), "keep.txt".to_string()), // Unchanged
        (PathBuf::from("C:\\d\\old2.txt"), "old2.txt".to_string()),
    ];
    let plan = build_plan(
        &items,
        &rule,
        ExtensionScope::Stem,
        NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    service.request_batch_rename(
        plan,
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        Some(crate::application::job_manager::WindowHandle(0x1234)),
    );

    notifier.wait_for_completion(file_op::BATCH_RENAME);

    // 実行対象（old1/old2）のみ rename され、Unchanged の keep.txt は触られない。
    let renames: Vec<_> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::Rename(p, n) => Some((p, n)),
            _ => None,
        })
        .collect();
    assert_eq!(
        renames,
        vec![
            (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
            (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
        ]
    );

    // 昇格確認の親窓（投入時の hwnd）がジョブから FS まで届く（#2346）。
    assert_eq!(
        *fs.rename_owners.lock().unwrap(),
        vec![Some(0x1234), Some(0x1234)]
    );

    // 完了通知は BATCH_RENAME・成功。
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::BATCH_RENAME
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_batch_rename_no_applicable_returns_none() {
    use crate::application::batch_rename::{ExtensionScope, FixedStringReplace, build_plan};
    use crate::domain::file_system::NameEquivalence;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // ヒットしないルール → 全項目 Unchanged → 実行対象 0 件。
    let rule = FixedStringReplace::new("zzz", "yyy");
    let items = vec![(PathBuf::from("C:\\d\\a.txt"), "a.txt".to_string())];
    let plan = build_plan(
        &items,
        &rule,
        ExtensionScope::Stem,
        NameEquivalence::IgnoreCase,
        |_| false,
        &|_| crate::application::rename_tokens::TokenLookup::EMPTY,
    );
    let job_id = service.request_batch_rename(
        plan,
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    // 実行対象が 0 件なのでジョブは投入されない（`request_batch_rename` はワーカーへ渡す前に
    // 同期で判定して `None` を返す）。待つ対象が無いため待ち合わせも不要。

    assert!(job_id.is_none());
    assert!(fs.get_calls().is_empty());
    assert!(notifier.completions.lock().unwrap().is_empty());
}

#[test]
fn test_request_change_attributes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\file.txt");
    let attrs = 123;
    service.request_change_attributes(vec![(target.clone(), attrs, u32::MAX)], fs.clone());

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::SetAttributes(t, a) => {
            assert_eq!(t, &target);
            assert_eq!(a, &attrs);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::CHANGE_ATTRIBUTES
    );
    assert!(completions[0].1.is_ok());
}

/// ジョブは entry の mask をそのまま FS へ渡す（#1464）。mask を落として `set_attributes`
/// （ローカルでは全ビット＝`u32::MAX` 扱い）へ退行すると、一覧の古い値で圧縮・暗号化を
/// 巻き戻す。既存テストは `u32::MAX` しか渡さないので、ここだけがその退行を捕まえる。
#[test]
fn test_request_change_attributes_passes_mask() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    service.request_change_attributes(
        vec![(a.clone(), 0x2, 0x2), (b.clone(), 0x800, 0x4800)],
        fs.clone(),
    );

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    assert_eq!(
        *fs.attribute_masks.lock().unwrap(),
        vec![(a, 0x2), (b, 0x4800)]
    );
}

#[test]
fn test_request_change_attributes_multi() {
    // 複数対象を 1 ジョブで処理し、各パスへ set_attributes が呼ばれる（#939）。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    service.request_change_attributes(
        vec![(a.clone(), 1, u32::MAX), (b.clone(), 2, u32::MAX)],
        fs.clone(),
    );

    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::SetAttributes(a, 1));
    assert_eq!(calls[1], CallLog::SetAttributes(b, 2));

    // 空 entries はジョブを起こさない。
    assert!(
        service
            .request_change_attributes(vec![], fs.clone())
            .is_none()
    );
}

/// 属性変更ジョブを直接走らせ、結果と Undo 用の適用集合を返す（#2668）。
/// 完了通知は文言（`String`）しか運ばないので、`mixed` のような型の中身はここで見る。
fn run_change_attributes(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
) -> (Result<(), AppError>, Vec<PathBuf>) {
    let token = std::sync::atomic::AtomicBool::new(false);
    let record = |_info: ProgressInfo| {};
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = ChangeAttributesJob {
        entries: paths.iter().map(|p| ((*p).clone(), 1, u32::MAX)).collect(),
        fs: fs_dyn,
    }
    .execute(&ctx);
    let applied = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .map(|u| u.items.iter().map(|(_, d)| d.clone()).collect())
        .unwrap_or_default();
    (result, applied)
}

/// 途中の 1 件が失敗しても残りへ続行し、失敗した項目だけを名指しする（#2668）。
/// 最初の失敗で打ち切りへ戻すと、`c` に `set_attributes` が呼ばれず calls が 2 件になる。
#[test]
fn change_attributes_continues_past_failure_and_names_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(b.clone(), || AppError::Unsupported);
    service.request_change_attributes(
        vec![
            (a.clone(), 1, u32::MAX),
            (b.clone(), 1, u32::MAX),
            (c.clone(), 1, u32::MAX),
        ],
        fs.clone(),
    );
    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let calls = fs.get_calls();
    assert_eq!(
        calls,
        vec![
            CallLog::SetAttributes(a, 1),
            CallLog::SetAttributes(b, 1),
            CallLog::SetAttributes(c, 1),
        ]
    );
    let completions = notifier.completions.lock().unwrap();
    let message = completions[0]
        .1
        .clone()
        .expect_err("失敗として完了すること");
    assert!(message.contains("b.txt"), "{message}");
    assert!(
        !message.contains("a.txt") && !message.contains("c.txt"),
        "{message}"
    );

    // 型の中身（names / cause / mixed）はジョブを直接走らせて見る。
    let (result, _) = run_change_attributes(
        &fs,
        &[
            &PathBuf::from("C:\\test\\a.txt"),
            &PathBuf::from("C:\\test\\b.txt"),
            &PathBuf::from("C:\\test\\c.txt"),
        ],
    );
    match result {
        Err(AppError::AttributesNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(names.contains("b.txt"), "{names}");
            assert!(
                !names.contains("a.txt") && !names.contains("c.txt"),
                "{names}"
            );
            assert!(matches!(*cause, AppError::Unsupported));
            assert!(!mixed);
        }
        other => panic!("AttributesNotChanged を期待: {other:?}"),
    }
}

/// 失敗した項目は Undo の適用集合に入らない（#2668）。適用できた a と c だけが載る。
#[test]
fn change_attributes_failure_records_only_applied_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(b.clone(), || AppError::Unsupported);
    service.request_change_attributes(
        vec![
            (a.clone(), 1, u32::MAX),
            (b.clone(), 1, u32::MAX),
            (c.clone(), 1, u32::MAX),
        ],
        fs.clone(),
    );
    notifier.wait_for_completion(file_op::CHANGE_ATTRIBUTES);

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載ること");
    assert!(!info.clean, "部分失敗なので clean=false");
    let applied: Vec<PathBuf> = info.items.iter().map(|(_, d)| d.clone()).collect();
    assert_eq!(applied, vec![a, c]);
}

/// 失敗の原因が揃わないと `mixed` が立つ（#2668）。原因は最初の失敗のものを添える。
#[test]
fn change_attributes_mixed_causes_sets_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || AppError::Unsupported);
        errors.insert(b.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(5))
        });
    }
    let (result, applied) = run_change_attributes(&fs, &[&a, &b]);
    match result {
        Err(AppError::AttributesNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(
                names.contains("a.txt") && names.contains("b.txt"),
                "{names}"
            );
            assert!(matches!(*cause, AppError::Unsupported));
            assert!(mixed);
        }
        other => panic!("AttributesNotChanged を期待: {other:?}"),
    }
    assert!(applied.is_empty());
}

/// キーが同じでも OS のコードが違う `Io` どうしは別の原因（#2668）。`message_key` だけで比べると
/// 「消えた」と「使用中」が 1 つの原因として畳まれ、`mixed` が偽になる。
#[test]
fn change_attributes_io_with_different_codes_is_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(2))
        });
        errors.insert(b.clone(), || {
            AppError::Io(std::io::Error::from_raw_os_error(32))
        });
    }
    let (result, _) = run_change_attributes(&fs, &[&a, &b]);
    assert!(
        matches!(
            result,
            Err(AppError::AttributesNotChanged { mixed: true, .. })
        ),
        "{result:?}"
    );

    // 同じ原因なら mixed は偽。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    {
        let mut errors = fs.attribute_errors.lock().unwrap();
        errors.insert(a.clone(), || AppError::Unsupported);
        errors.insert(b.clone(), || AppError::Unsupported);
    }
    let (result, _) = run_change_attributes(&fs, &[&a, &b]);
    assert!(
        matches!(
            result,
            Err(AppError::AttributesNotChanged { mixed: false, .. })
        ),
        "{result:?}"
    );
}

/// 対象が 1 件なら包まず元のエラーを返す（#2668）。どの項目かは利用者に分かっており、
/// 包むと `Unsupported` のトーストがモーダルへ変わる。
#[test]
fn change_attributes_single_failure_returns_original_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(a.clone(), || AppError::Unsupported);
    let (result, applied) = run_change_attributes(&fs, &[&a]);
    assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    assert!(applied.is_empty());
}

/// 属性変更ジョブを、`cancel_at` 回目の進捗報告でキャンセルを立てて走らせる（#2668）。
/// 進捗は各項目の処理直前に報告され、キャンセルはその次の項目の前で効く。
fn run_change_attributes_cancelling(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    cancel_at: usize,
) -> (Result<(), AppError>, bool) {
    let token = std::sync::atomic::AtomicBool::new(cancel_at == 0);
    let reports = std::sync::atomic::AtomicUsize::new(0);
    let record = |_info: ProgressInfo| {
        let n = reports.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == cancel_at {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = ChangeAttributesJob {
        entries: paths.iter().map(|p| ((*p).clone(), 1, u32::MAX)).collect(),
        fs: fs_dyn,
    }
    .execute(&ctx);
    let clean = ctx.transfer_undo.borrow().as_ref().is_some_and(|u| u.clean);
    (result, clean)
}

/// 失敗のあとでキャンセルしても、失敗の通知を優先する（#2668）。キャンセルの判定を先に置くと
/// 失敗した項目が Notice のトーストに埋もれる。キャンセル以降の項目は処理しない。
#[test]
fn change_attributes_cancel_after_failure_reports_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.attribute_errors
        .lock()
        .unwrap()
        .insert(a.clone(), || AppError::Unsupported);
    // 2 回目の報告（b の直前）で立てる → b は処理され、c の前で止まる。
    let (result, clean) = run_change_attributes_cancelling(&fs, &[&a, &b, &c], 2);
    match result {
        Err(AppError::AttributesNotChanged { names, .. }) => {
            assert!(
                names.contains("a.txt") && !names.contains("b.txt"),
                "{names}"
            );
        }
        other => panic!("AttributesNotChanged を期待: {other:?}"),
    }
    assert!(!clean);
    assert_eq!(
        fs.get_calls(),
        vec![CallLog::SetAttributes(a, 1), CallLog::SetAttributes(b, 1)]
    );
}

/// 失敗なしのキャンセルは従来どおり `OperationCancelled`（#2668）。
#[test]
fn change_attributes_cancel_without_failure_is_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, clean) = run_change_attributes_cancelling(&fs, &[&a, &b], 0);
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!clean);
    assert!(fs.get_calls().is_empty());
}

/// ブロックの解除（#1373）はフォルダーを再帰するが、reparse point のフォルダーへは降りない。
/// フォルダー自身（起点も配下も）も削除対象に入る。
#[test]
fn unblock_recurses_into_folders_but_not_into_reparse_points() {
    use crate::domain::file_system::{FileItem, FileType};
    use std::collections::HashSet;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let root = PathBuf::from("C:\\r");
    let a = PathBuf::from("C:\\r\\a.txt");
    let sub = PathBuf::from("C:\\r\\sub");
    let b = PathBuf::from("C:\\r\\sub\\b.txt");
    let link = PathBuf::from("C:\\r\\link");
    let c = PathBuf::from("C:\\r\\link\\c.txt");

    fs.mark_as_dir(root.clone());
    fs.set_directory_listing(
        root.clone(),
        vec![
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 0, None, 0),
            FileItem::new(
                "sub".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "link".to_string(),
                link.clone(),
                FileType::Directory,
                0,
                None,
                FILE_ATTRIBUTE_REPARSE_POINT,
            ),
        ],
    );
    fs.set_directory_listing(
        sub.clone(),
        vec![FileItem::new(
            "b.txt".to_string(),
            b.clone(),
            FileType::File,
            0,
            None,
            0,
        )],
    );
    // reparse point の配下。降りていないことをこの一覧が呼ばれていないことで確認する。
    fs.set_directory_listing(
        link.clone(),
        vec![FileItem::new(
            "c.txt".to_string(),
            c.clone(),
            FileType::File,
            0,
            None,
            0,
        )],
    );

    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![root.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: HashSet<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    let expected: HashSet<PathBuf> = [root, a, sub, b, link].into_iter().collect();
    assert_eq!(targets, expected);
    assert!(
        !targets.contains(&c),
        "reparse point の配下は対象に入らない"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 5);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_ok());
}

/// `removed` には `remove_zone_identifier` が実際に消した件数だけが積まれる。
#[test]
fn unblock_counts_only_removed_streams() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a.clone(), b.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::RemoveZoneIdentifier(a));
    assert_eq!(calls[1], CallLog::RemoveZoneIdentifier(b));
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 2);
}

/// 途中の 1 件が失敗しても、他の対象の解除は止めない（可逆性が無い操作なので途中で
/// 打ち切る理由が無い）。ただし完了通知はエラーになる。
#[test]
fn unblock_continues_after_a_failure_and_reports_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    *fs.should_fail.lock().unwrap() = true;
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a.clone(), b.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2, "1 件目の失敗で止まらない");
    assert_eq!(calls[0], CallLog::RemoveZoneIdentifier(a));
    assert_eq!(calls[1], CallLog::RemoveZoneIdentifier(b));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// 起点フォルダーの 1 つが列挙できなくても（アクセス拒否等）、そのフォルダー自身と**他の起点**の
/// 解除は行い、失敗は完了通知に載せる。起点が複数ある本ジョブで `ApplyViewPropsJob` と同じ
/// 「起点の失敗＝ジョブ失敗」にすると、10 件のファイルと読めないフォルダー 1 つを選んだ利用者は
/// 1 件も解除されずにエラーだけ見ることになる（セルフレビュー指摘）。
#[test]
fn unblock_keeps_going_when_a_root_folder_cannot_be_listed() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let bad = PathBuf::from("C:\\r\\bad");
    let a = PathBuf::from("C:\\r\\a.txt");
    fs.mark_as_dir(bad.clone());
    fs.set_error(bad.clone(), "access denied".to_string());
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![bad.clone(), a.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: Vec<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        vec![bad, a],
        "読めないフォルダー自身と、他の起点のファイルは解除されること"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 2);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "列挙の失敗は黙らず完了通知に載せること"
    );
}

/// **配下**のフォルダーが列挙できないときも、黙って成功にしない（PR#2180 レビュー P1）。
/// 読めなかった枝の子孫は 1 件も対象に入らないので、`Ok` で終えると完了側が「解除しました」の
/// 成功トーストを出し、利用者はその枝の `Zone.Identifier` が残ったことを知れない。
/// 他の枝（`a.txt`）と読めないフォルダー自身は解除しつつ、完了通知は `Err` にする。
#[test]
fn unblock_reports_failure_when_a_subfolder_cannot_be_listed() {
    use crate::domain::file_system::{FileItem, FileType};
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let root = PathBuf::from("C:\\r");
    let bad = PathBuf::from("C:\\r\\bad");
    let a = PathBuf::from("C:\\r\\a.txt");
    fs.mark_as_dir(root.clone());
    fs.set_directory_listing(
        root.clone(),
        vec![
            FileItem::new(
                "bad".to_string(),
                bad.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 0, None, 0),
        ],
    );
    // `bad` は一覧に登録せず、`exists` にも無いので `list_directory` が `PathNotFound` を返す。
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![root.clone()], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let targets: Vec<PathBuf> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::RemoveZoneIdentifier(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        vec![root, bad, a],
        "読めない枝以外は解除されること"
    );
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].1.is_err(),
        "配下の列挙失敗を成功扱いにしてはならない"
    );
}

/// 空の `roots` はジョブを起こさない。
#[test]
fn unblock_with_no_roots_submits_nothing() {
    let fs = Arc::new(MockFileSystem::new(vec![]).zone_identifier_removal());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    assert!(
        service
            .request_unblock_items(vec![], fs.clone(), removed)
            .is_none()
    );
}

/// `supports_zone_identifier_removal()` が `false` の FS では、1 件も触らずに失敗する
/// （UI 側が先に弾く前提だが、ジョブ側も最後の砦として確かめる）。
#[test]
fn unblock_on_a_filesystem_without_the_capability_fails_without_touching_it() {
    let fs = Arc::new(MockFileSystem::new(vec![])); // zone_identifier_removal() を呼ばない
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    service.request_unblock_items(vec![a], fs.clone(), removed.clone());

    notifier.wait_for_completion(file_op::UNBLOCK_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    let calls = fs.get_calls();
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::RemoveZoneIdentifier(_))),
        "対応していない FS は 1 件も触らない"
    );
    assert_eq!(removed.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn test_request_update_timestamps_multi() {
    // 複数対象を 1 ジョブで処理し、各パスへ update_timestamps が呼ばれる（#939）。
    use crate::domain::file_system::FileTimestamps;
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let ts = FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    service.request_update_timestamps(
        vec![(a.clone(), ts), (b.clone(), ts)],
        vec![],
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::UPDATE_TIMESTAMPS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], CallLog::UpdateTimestamps(a));
    assert_eq!(calls[1], CallLog::UpdateTimestamps(b));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::UPDATE_TIMESTAMPS
    );
    assert!(completions[0].1.is_ok());

    // 空 entries はジョブを起こさない。
    assert!(
        service
            .request_update_timestamps(vec![], vec![], fs.clone(), None)
            .is_none()
    );
}

#[test]
fn test_update_timestamps_partial_failure_reports_applied_subset() {
    // 途中で失敗しても「実際に適用できた分」を完了通知へ載せる（#939）。これが無いと部分変更が
    // Undo 履歴に残らず、次の `Z`（Undo）が 1 つ前の無関係な操作を取り消してしまう。
    use crate::domain::file_system::FileTimestamps;
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    // 2 件目で失敗させる。
    fs.set_error(b.clone(), "boom".to_string());

    let ts = FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    service.request_update_timestamps(
        vec![(a.clone(), ts), (b.clone(), ts), (c.clone(), ts)],
        vec![],
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::UPDATE_TIMESTAMPS);

    // 失敗した 2 件目を飛ばして 3 件目も試行する（#2672）。
    let calls = fs.get_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0], CallLog::UpdateTimestamps(a.clone()));
    assert_eq!(calls[1], CallLog::UpdateTimestamps(b));
    assert_eq!(calls[2], CallLog::UpdateTimestamps(c.clone()));

    // 完了通知はエラー。ただし適用できた a と c だけが実績として載る。
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert!(!info.clean, "部分失敗なので clean=false");
    let applied: Vec<&PathBuf> = info.items.iter().map(|(p, _)| p).collect();
    assert_eq!(applied, vec![&a, &c], "成功した a と c だけが適用済み");
}

/// タイムスタンプ変更ジョブを直接走らせ、結果と Undo 用の適用集合を返す（#2672）。
/// `cancel_at` 回目の進捗報告でキャンセルを立てる（0 なら最初から立てる、`None` は立てない）。
/// 進捗は各項目の処理直前に報告され、キャンセルはその次の項目の前で効く。
fn run_update_timestamps(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool) {
    run_update_timestamps_named(fs, paths, vec![], cancel_at)
}

/// [`run_update_timestamps`] に表示名（投入側が運ぶ名前）を渡せる版。
fn run_update_timestamps_named(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    names: Vec<String>,
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool) {
    let (result, applied, clean, _) =
        run_update_timestamps_with_progress(fs, paths, names, cancel_at);
    (result, applied, clean)
}

/// [`run_update_timestamps_named`] に加え、進捗報告が受けた `current_item_name` を順に返す（#2674）。
fn run_update_timestamps_with_progress(
    fs: &Arc<MockFileSystem>,
    paths: &[&PathBuf],
    names: Vec<String>,
    cancel_at: Option<usize>,
) -> (Result<(), AppError>, Vec<PathBuf>, bool, Vec<String>) {
    let token = std::sync::atomic::AtomicBool::new(cancel_at == Some(0));
    let reports = std::sync::atomic::AtomicUsize::new(0);
    let progress_names = std::sync::Mutex::new(Vec::new());
    let record = |info: ProgressInfo| {
        progress_names.lock().unwrap().push(info.current_item_name);
        let n = reports.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if Some(n) == cancel_at {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let ts = crate::domain::file_system::FileTimestamps {
        modified: Some(std::time::UNIX_EPOCH),
        ..Default::default()
    };
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let result = UpdateTimestampsJob {
        entries: paths.iter().map(|p| ((*p).clone(), ts)).collect(),
        names,
        fs: fs_dyn,
        hwnd: None,
    }
    .execute(&ctx);
    let undo = ctx.transfer_undo.borrow();
    let applied = undo
        .as_ref()
        .map(|u| u.items.iter().map(|(_, d)| d.clone()).collect())
        .unwrap_or_default();
    let clean = undo.as_ref().is_some_and(|u| u.clean);
    drop(undo);
    (result, applied, clean, progress_names.into_inner().unwrap())
}

/// 失敗した項目だけを名指しし、他の項目は名前に入れない（#2672）。
#[test]
fn update_timestamps_continues_past_failure_and_names_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(b.clone(), "boom".to_string());
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(names.contains("b.txt"), "{names}");
            assert!(
                !names.contains("a.txt") && !names.contains("c.txt"),
                "{names}"
            );
            assert!(
                matches!(*cause, AppError::Unknown(ref m) if *m == crate::domain::error::ErrorDetail::from("boom"))
            );
            assert!(!mixed);
        }
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
    assert_eq!(applied, vec![a, c]);
    assert!(!clean);
}

/// 失敗の原因が揃わないと `mixed` が立つ。原因は最初の失敗のものを添える（#2672）。
#[test]
fn update_timestamps_mixed_causes_sets_mixed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(b.clone(), "boom-b".to_string());
    fs.set_error(c.clone(), "boom-c".to_string());
    let (result, applied, _) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged {
            names,
            cause,
            mixed,
        }) => {
            assert!(
                names.contains("b.txt") && names.contains("c.txt"),
                "{names}"
            );
            assert!(
                matches!(*cause, AppError::Unknown(ref m) if *m == crate::domain::error::ErrorDetail::from("boom-b"))
            );
            assert!(mixed);
        }
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
    assert_eq!(applied, vec![a]);
}

/// 対象が 1 件なら包まず元のエラーを返す（#2672）。
#[test]
fn update_timestamps_single_failure_returns_original_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    fs.set_error(a.clone(), "boom".to_string());
    let (result, applied, _) = run_update_timestamps(&fs, &[&a], None);
    assert!(
        matches!(result, Err(AppError::Unknown(ref m)) if *m == crate::domain::error::ErrorDetail::from("boom")),
        "{result:?}"
    );
    assert!(applied.is_empty());
}

/// 失敗のあとでキャンセルしても、失敗の通知を優先する（#2672）。キャンセル以降の項目は処理しない。
#[test]
fn update_timestamps_cancel_after_failure_reports_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.set_error(a.clone(), "boom".to_string());
    // 2 回目の報告（b の直前）で立てる → b は処理され、c の前で止まる。
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], Some(2));
    match result {
        Err(AppError::TimestampsNotChanged { names, .. }) => {
            assert!(
                names.contains("a.txt") && !names.contains("b.txt"),
                "{names}"
            );
        }
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
    assert_eq!(applied, vec![b.clone()]);
    assert!(!clean);
    assert_eq!(
        fs.get_calls(),
        vec![CallLog::UpdateTimestamps(a), CallLog::UpdateTimestamps(b)]
    );
}

/// クラウドのフラット ID パスでは `file_name` が ID になる。失敗通知には投入側が運んだ表示名を
/// 出す（#2672）。`file_name` へ退行すると names に `1AbCdEf` が出る。
#[test]
fn update_timestamps_names_failure_by_display_name_not_flat_id() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("gdrive://1AbCdEf");
    let b = PathBuf::from("gdrive://2XyZ");
    fs.set_error(a.clone(), "boom".to_string());
    let (result, _, _) = run_update_timestamps_named(
        &fs,
        &[&a, &b],
        vec!["report.txt".to_string(), "memo.txt".to_string()],
        None,
    );
    match result {
        Err(AppError::TimestampsNotChanged { names, .. }) => {
            assert!(names.contains("report.txt"), "{names}");
            assert!(!names.contains("1AbCdEf"), "{names}");
            assert!(!names.contains("memo.txt"), "{names}");
        }
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
}

/// 進捗ダイアログの項目名も投入側が運んだ表示名で出す（#2674）。`report_item_progress(path)`
/// へ退行すると `file_name` 由来の file id（`1AbCdEf`）が出る。
#[test]
fn update_timestamps_progress_shows_display_name_not_flat_id() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("gdrive://1AbCdEf");
    let b = PathBuf::from("gdrive://2XyZ");
    let (result, _, _, progress) = run_update_timestamps_with_progress(
        &fs,
        &[&a, &b],
        vec!["report.txt".to_string(), "memo.txt".to_string()],
        None,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress, vec!["report.txt", "memo.txt"]);
}

/// 表示名が運ばれない（添字が範囲外）ときは、進捗の項目名をパスのファイル名へ落とす（#2674）。
/// 落とし先が空文字列になると、進捗ダイアログの項目名が空になる。
#[test]
fn update_timestamps_progress_falls_back_to_file_name_without_names() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, _, _, progress) =
        run_update_timestamps_with_progress(&fs, &[&a, &b], vec!["first.txt".to_string()], None);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress, vec!["first.txt", "b.txt"]);
}

/// 接続そのものを失ったら残りは試さず、変更できなかった項目に含める（#2672）。続行すると
/// 残り全件が 1 件ずつ再接続・再認証を試みる。
#[test]
fn update_timestamps_stops_on_connection_loss() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let c = PathBuf::from("C:\\test\\c.txt");
    fs.timestamp_errors.lock().unwrap().insert(b.clone(), || {
        AppError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
    });
    let (result, applied, clean) = run_update_timestamps(&fs, &[&a, &b, &c], None);
    match result {
        Err(AppError::TimestampsNotChanged { names, cause, .. }) => {
            assert!(
                names.contains("b.txt") && names.contains("c.txt"),
                "{names}"
            );
            assert!(!names.contains("a.txt"), "{names}");
            assert!(matches!(*cause, AppError::Io(_)));
        }
        other => panic!("TimestampsNotChanged を期待: {other:?}"),
    }
    assert_eq!(
        fs.get_calls(),
        vec![
            CallLog::UpdateTimestamps(a.clone()),
            CallLog::UpdateTimestamps(b)
        ]
    );
    assert_eq!(applied, vec![a]);
    assert!(!clean);
}

/// 失敗なしのキャンセルは従来どおり `OperationCancelled`（#2672）。
#[test]
fn update_timestamps_cancel_without_failure_is_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let a = PathBuf::from("C:\\test\\a.txt");
    let b = PathBuf::from("C:\\test\\b.txt");
    let (result, _, clean) = run_update_timestamps(&fs, &[&a, &b], Some(0));
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!clean);
    assert!(fs.get_calls().is_empty());
}

/// `(複製元, 表示名, 生成する名前)` から投入用の項目を組む（#1427）。複製先は複製元の親
/// フォルダー——このファイルのテストはすべて複製元と同じ親を宛先に使う通常ビューの形。
fn dup_item(source: &str, new_name: &str) -> crate::application::job_manager::DuplicateItem {
    let source = PathBuf::from(source);
    let dest_dir = crate::domain::virtual_path::VirtualPath::from_physical(
        source.parent().unwrap().to_path_buf(),
    );
    crate::application::job_manager::DuplicateItem {
        display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
        source,
        new_name: new_name.to_string(),
        dest_dir,
    }
}

#[test]
fn test_request_duplicate_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let source = PathBuf::from("C:\\test\\source.txt");
    let dest_dir = PathBuf::from("C:\\test");
    let new_name = "copy.txt".to_string();
    service.request_duplicate_items(
        vec![dup_item("C:\\test\\source.txt", "copy.txt")],
        fs.clone(),
        None,
        Default::default(),
    );

    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DuplicateItem(s, d, n) => {
            assert_eq!(s, &source);
            assert_eq!(d, &dest_dir);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::DUPLICATE_ITEM
    );
    assert!(completions[0].1.is_ok());
}

/// #1427: 複数対象は 1 ジョブで全件複製し、実績（`(複製元, 生成物)`）を載せること。
///
/// 生成物のパスは `join_child(dest_dir, new_name)` で組む——`dest_dir.join()` は URL / ID
/// チェーンに `\` を挿すので、FS 境界の規約を破る（#1086 と同型）。ここは Undo が消しに行く
/// 対象なので、形が崩れると `Z` が何も消せない。
#[test]
fn duplicate_job_processes_every_item_and_reports_created_paths() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // 宛先は SharePoint 相当の URL。`dest_dir.join(name)` だと `…/Folder1\a~1.txt` になる。
    const CLOUD_DIR: &str = "https://example.sharepoint.com/Shared%20Documents/Folder1";
    service.request_duplicate_items(
        vec![
            dup_item(&format!("{CLOUD_DIR}/a.txt"), "a~1.txt"),
            dup_item(&format!("{CLOUD_DIR}/b.txt"), "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2, "選んだ件数ぶん複製すること");
    assert!(matches!(&calls[1], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from(format!("{CLOUD_DIR}/b.txt"))
            && d == &PathBuf::from(CLOUD_DIR)
            && n == "b~1.txt"));

    let completions = notifier.completions.lock().unwrap();
    assert!(completions[0].1.is_ok());
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert!(info.clean, "全件成功なので clean=true");
    // `PathBuf` の `==` は Windows で `/` と `\` を同一視するため素通りする（#958 / #1086）。
    // 文字列で見ること。
    let created: Vec<String> = info
        .items
        .iter()
        .map(|(_, dest)| dest.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        created,
        vec![
            format!("{CLOUD_DIR}/a~1.txt"),
            format!("{CLOUD_DIR}/b~1.txt")
        ],
        "FS 境界のパスは `/` で組み立てるべき"
    );
    let sources: Vec<&PathBuf> = info.items.iter().map(|(src, _)| src).collect();
    assert_eq!(
        sources,
        vec![
            &PathBuf::from(format!("{CLOUD_DIR}/a.txt")),
            &PathBuf::from(format!("{CLOUD_DIR}/b.txt"))
        ],
        "複製元は投入した値をそのまま返すこと（Undo レコードの突き合わせキー）"
    );
}

/// #1427: 1 件失敗しても残りは複製し、**作れた分**を実績に載せて取りこぼしを名指しすること。
///
/// 複数選択の複製は独立した N 個の生成なので、異常名（末尾ピリオド等）が 1 つ混ざっただけで
/// 他が全部落ちるのは筋が通らない。実績を載せないと、作られた分が履歴に残らず直後の `Z` が
/// 1 つ前の無関係な操作を取り消す（#1720 の教訓）。
#[test]
fn duplicate_job_keeps_going_after_a_failure_and_names_the_skipped() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\b.txt", "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    assert_eq!(fs.get_calls().len(), 2, "失敗した次の項目も試みること");
    let completions = notifier.completions.lock().unwrap();
    let err = completions[0]
        .1
        .as_ref()
        .expect_err("部分失敗は Err で返す");
    assert_eq!(
        err,
        &crate::domain::error::AppError::ItemsNotTransferred("a.txt".to_string()).to_string(),
        "作れなかった複製元を名指しすること"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert!(!info.clean, "部分失敗なので clean=false");
    let created: Vec<&PathBuf> = info.items.iter().map(|(src, _)| src).collect();
    assert_eq!(
        created,
        vec![&PathBuf::from("C:\\test\\b.txt")],
        "成功した分だけが実績になること"
    );
}

/// #2677: 連番（同じ source が複数回現れるバッチ）では、その source の 1 件が失敗したら
/// **その source の残りは試さず**、取りこぼしとして `new_name` で報告する。他の source は続行する。
///
/// ここは連番 `a` の**先頭**を複製元ごと失敗させる形（`b` は先に成功し、実績は `b` の 1 件）。
/// 途中の 1 個が失敗する形は `duplicate_job_keeps_a_series_prefix_when_a_middle_copy_fails`。
/// 打ち切り規則を消すと `a~2` / `a~3` も試されて呼び出しが 4 件になり落ちる。
#[test]
fn duplicate_job_stops_the_rest_of_a_series_after_a_failure() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\b.txt", "b~1.txt"),
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\a.txt", "a~2.txt"),
            dup_item("C:\\test\\a.txt", "a~3.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2, "失敗した連番の残りは試さないこと");
    assert!(
        !calls.iter().any(
            |c| matches!(c, CallLog::DuplicateItem(_, _, n) if n == "a~2.txt" || n == "a~3.txt")
        )
    );
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0]
            .1
            .as_ref()
            .expect_err("部分失敗は Err で返す"),
        &crate::domain::error::AppError::ItemsNotTransferred(
            "a~1.txt, a~2.txt, a~3.txt".to_string()
        )
        .to_string(),
        "連番の取りこぼしは new_name で名指しすること"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert_eq!(info.items.len(), 1);
    assert_eq!(info.items[0].0, PathBuf::from("C:\\test\\b.txt"));
}

/// #2677: 連番の**途中**が失敗したら、それより前に作れた分は残し、後ろは試さない——実績が
/// 複製元の項目列の先頭からの連続になること。Undo 側（`duplicate_actuals`）は同じ複製元の
/// 項目と実績を出現順に対にするので、ここが崩れる（`a~2` が失敗して `a~3` が作られる）と
/// `a~3` の生成物が `a~2` の記録に結び付く。
#[test]
fn duplicate_job_keeps_a_series_prefix_when_a_middle_copy_fails() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(
        crate::domain::fs_boundary_path::join_child(Path::new("C:\\test"), "a~2.txt"),
        "boom".to_string(),
    );
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\a.txt", "a~2.txt"),
            dup_item("C:\\test\\a.txt", "a~3.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let names: Vec<String> = fs
        .get_calls()
        .iter()
        .filter_map(|c| match c {
            CallLog::DuplicateItem(_, _, n) => Some(n.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["a~1.txt", "a~2.txt"], "失敗の後ろは試さない");
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0]
            .1
            .as_ref()
            .expect_err("部分失敗は Err で返す"),
        &crate::domain::error::AppError::ItemsNotTransferred("a~2.txt, a~3.txt".to_string())
            .to_string(),
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    let created: Vec<String> = info
        .items
        .iter()
        .map(|(_, d)| d.to_string_lossy().into_owned())
        .collect();
    assert_eq!(created.len(), 1);
    assert!(created[0].ends_with("a~1.txt"), "{created:?}");
}

/// #2066: 中止の旗は項目の**内部**にも届く。1 件目の複製中に旗が立ったら 2 件目へ進まず、
/// 作れた 1 件だけを実績に載せて `OperationCancelled` で終わること。
///
/// `DuplicateJob` が `ctx.cancellation_token` を `duplicate_item` へ渡していないと、モックは
/// 旗を立てられず 2 件とも作られて `Ok` になる。
#[test]
fn duplicate_job_stops_inside_an_item_when_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_raise_cancel_on_duplicate(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item("C:\\test\\a.txt", "a~1.txt"),
            dup_item("C:\\test\\b.txt", "b~1.txt"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1, "1 件目の内部で止まり 2 件目へ進まないこと");
    assert!(matches!(&calls[0], CallLog::DuplicateItem(s, _, n)
        if s == &PathBuf::from("C:\\test\\a.txt") && n == "a~1.txt"));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0].1,
        Err(crate::domain::error::AppError::OperationCancelled.to_string()),
        "中止で終わること"
    );

    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert!(!info.clean, "中止なので clean=false");
    assert_eq!(info.items.len(), 1, "作れた 1 件だけが実績になること");
    assert_eq!(info.items[0].0, PathBuf::from("C:\\test\\a.txt"));
}

/// #2066（PR#2067 レビュー P1）: 1 件の**内部**で宛先を途中まで作ってから中止されたら、その
/// 部分生成物を実績に載せること。載せないと部分複製が残ったまま履歴が積まれず
/// （`build_duplicate_record` は実績が空なら記録しない）、次の `Z` が 1 つ前の無関係な操作を
/// 取り消す。
///
/// 載る値は**合成パスでなく、FS が戻り値で返した実 id**であること（帰属が FS 側にある
/// 印。合成パス `join_child(dest_dir, new_name)` に戻す変異でも赤にならないと縛れていない）。
/// 中止で `created` へ積まない実装では `items` が空で赤。
#[test]
fn duplicate_job_records_the_partial_product_of_a_cancelled_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_cancel_inside_duplicate_leaving_partial(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![dup_item("C:\\test\\dir", "dir~1")],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(
        completions[0].1,
        Err(crate::domain::error::AppError::OperationCancelled.to_string()),
        "結末は中止のまま"
    );
    let undos = notifier.transfer_undos.lock().unwrap();
    let info = undos[0].as_ref().expect("実績が載っていること");
    assert!(!info.clean, "中止なので clean=false");
    assert_eq!(
        info.items,
        vec![(
            PathBuf::from("C:\\test\\dir"),
            PathBuf::from("mock-real-id:dir~1")
        )],
        "FS が返した実 id が生成物として載ること"
    );
}

/// #1427: 1 件も作れなかったときは最初のエラーをそのまま返すこと。
///
/// 名前を挙げる形（`ItemsNotTransferred`）へ丸めると、単一複製の失敗が現行より粗くなる
/// ——理由が唯一の手掛かりなので握り潰さない。
#[test]
fn duplicate_job_surfaces_the_original_error_when_nothing_was_created() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_error(PathBuf::from("C:\\test\\a.txt"), "boom".to_string());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![dup_item("C:\\test\\a.txt", "a~1.txt")],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let completions = notifier.completions.lock().unwrap();
    let err = completions[0].1.as_ref().expect_err("失敗は Err で返す");
    assert!(err.contains("boom"), "元のエラーをそのまま返すこと: {err}");
    assert!(
        !err.contains(
            &crate::domain::error::AppError::ItemsNotTransferred(String::new()).to_string()
        ),
        "名前を挙げる形へ丸めないこと: {err}"
    );
}

/// #1427: 対象が空なら投入しない。ジョブが 1 件も触らずに完了すると、進捗ダイアログと
/// 再列挙だけが起きて履歴に空のレコードが積まれる。
#[test]
fn duplicate_request_with_no_items_is_not_submitted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    assert!(
        service
            .request_duplicate_items(vec![], fs.clone(), None, Default::default(),)
            .is_none()
    );
    assert!(fs.get_calls().is_empty());
}

/// `(複製元, 生成する名前, 複製先)` から投入用の項目を組む——`dup_item` と違い、複製先を
/// 明示的に指定できる（検索結果からの複製のように親が複製元と一致しない項目を作るため, #2261）。
fn dup_item_to(
    source: &str,
    new_name: &str,
    dest_dir: &str,
) -> crate::application::job_manager::DuplicateItem {
    let source = PathBuf::from(source);
    crate::application::job_manager::DuplicateItem {
        display_name: source.file_name().unwrap().to_string_lossy().into_owned(),
        source,
        new_name: new_name.to_string(),
        dest_dir: crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(dest_dir)),
    }
}

/// #2261: 項目ごとに違う宛先へ複製すること。全項目を 1 つの `dest_dir` へまとめて渡していた
/// 頃の実装へ戻す変異では、2 件目が 1 件目の宛先へ複製されて赤になる。
#[test]
fn each_item_is_duplicated_into_its_own_dest_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_duplicate_items(
        vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\b\\x.txt", "x~1.txt", "C:\\b"),
        ],
        fs.clone(),
        None,
        Default::default(),
    );
    notifier.wait_for_completion(file_op::DUPLICATE_ITEM);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 2);
    assert!(matches!(&calls[0], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from("C:\\a\\x.txt") && d == &PathBuf::from("C:\\a") && n == "x~1.txt"));
    assert!(matches!(&calls[1], CallLog::DuplicateItem(s, d, n)
        if s == &PathBuf::from("C:\\b\\x.txt") && d == &PathBuf::from("C:\\b") && n == "x~1.txt"));
}

/// 宛先の第 1 階層（`C:\a` / `C:\b`）ごとに違う `ResourceKey::Volume` を宣言する FS。
/// `MockFileSystem` は `resource_key` を宣言しない（既定 `None` → `Instance`、常に 1 つに
/// 畳まる）ので、実在のローカル FS がボリュームごとに分けるのと同じ状況を作るための代役。
struct PerTopSegmentVolumeFs(MockFileSystem);

impl FileSystem for PerTopSegmentVolumeFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<crate::domain::FileItem, AppError> {
        self.0.get_item(path)
    }
    fn resource_key(&self, path: &Path) -> Option<ResourceKey> {
        // ボリュームを解決できない場所（subst・ジャンクション先など）の代役。
        if path.starts_with("C:\\unresolved") {
            return Some(ResourceKey::All);
        }
        let top: Vec<u16> = path
            .components()
            .take(3)
            .collect::<PathBuf>()
            .to_string_lossy()
            .encode_utf16()
            .collect();
        Some(ResourceKey::Volume(top))
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(&self.0)
    }
}

/// #2261: `resource_keys` は宛先が複数あれば両方を含み、同じ宛先が複数件あっても重複しない
/// こと。重複したまま予約すると同じ資源キーを持つはずのジョブどうしが誤って並走したり、
/// 逆に無関係な資源まで直列化したりする。
#[test]
fn resource_keys_cover_every_destination() {
    let fs: Arc<dyn FileSystem> = Arc::new(PerTopSegmentVolumeFs(MockFileSystem::new(vec![])));
    let job = DuplicateJob {
        items: vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\b\\x.txt", "x~1.txt", "C:\\b"),
            dup_item_to("C:\\b\\y.txt", "y~1.txt", "C:\\b"),
        ],
        fs: fs.clone(),
        hwnd: None,
        acl: Default::default(),
    };
    let keys = job.resource_keys();
    assert_eq!(keys.len(), 2, "宛先 2 つぶんのキーに畳むこと: {keys:?}");
    let expected_a =
        crate::domain::file_system::resource_key_of(fs.as_ref(), &PathBuf::from("C:\\a"));
    let expected_b =
        crate::domain::file_system::resource_key_of(fs.as_ref(), &PathBuf::from("C:\\b"));
    assert!(
        keys.iter()
            .any(|k| crate::application::job_manager::scheduler::conflicts(k, &expected_a)),
        "C:\\a 宛のキーが無い: {keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| crate::application::job_manager::scheduler::conflicts(k, &expected_b)),
        "C:\\b 宛のキーが無い: {keys:?}"
    );
}

/// #2261: 宛先の 1 つでもボリュームを解決できなければ（`All`）、ジョブ全体が `All` になる
/// こと。`conflicts` で重複を判定すると `All` は何とでも競合するので、**先に別のキーが入って
/// いると `All` のほうが捨てられ**、解決できなかった宛先を使う別のジョブと並走する
/// （`transfer_keys` が 2026-09-13 に実機で踏んだ形）。`All` を 2 件目以降に置くのが要点。
#[test]
fn resource_keys_fall_back_to_all_when_a_later_destination_is_unresolved() {
    let fs: Arc<dyn FileSystem> = Arc::new(PerTopSegmentVolumeFs(MockFileSystem::new(vec![])));
    let job = DuplicateJob {
        items: vec![
            dup_item_to("C:\\a\\x.txt", "x~1.txt", "C:\\a"),
            dup_item_to("C:\\unresolved\\y.txt", "y~1.txt", "C:\\unresolved"),
        ],
        fs,
        hwnd: None,
        acl: Default::default(),
    };
    let keys = job.resource_keys();
    assert!(
        matches!(keys.as_slice(), [ResourceKey::All]),
        "解決できない宛先が 1 つでもあればジョブ全体を All にすること: {keys:?}"
    );
}

#[test]
fn test_request_compress_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    // 宛先の拡張子（`.zip`）と選んだ形式（7z）をわざとずらし、ジョブが**形式のほうを**
    // 運んでいることを確かめる（#866）。一致させると取り違えても緑になる。
    let dst = PathBuf::from("C:\\dst\\archive.zip");
    service.request_compress_items(
        srcs.clone(),
        fs.clone(),
        dst.clone(),
        fs.clone(),
        CompressOptions::new(
            ArchiveFormat::SevenZ,
            Some("hunter2".to_string()),
            CompressionLevel::default(),
        )
        .unwrap(),
    );

    notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CompressItems(s, d, format, password, _level) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
            assert_eq!(*format, ArchiveFormat::SevenZ);
            // 鍵もジョブを通って FS まで届く（#1650）。ここを見ないと、ジョブが鍵を
            // 落としても「圧縮は動いた」だけで緑になる。
            assert_eq!(password.as_deref(), Some("hunter2"));
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::COMPRESS_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_extract_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let src = PathBuf::from("C:\\src\\archive.zip");
    let dst = PathBuf::from("C:\\dst");
    service.request_extract_items(
        src.clone(),
        fs.clone(),
        dst.clone(),
        fs.clone(),
        crate::domain::archive_format::ExtractOptions::default(),
    );

    notifier.wait_for_completion(file_op::EXTRACT_ITEMS);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::ExtractItems(s, d, _) => {
            assert_eq!(s, &src);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::EXTRACT_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file_resolves_unique_name() {
    // #1079: 一意名の解決はジョブ（ワーカースレッド）が行う。既存の "New File" があれば
    // "New File (2)" へ採番されること。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    service.request_create_file(
        parent_path.clone(),
        "New File".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_FILE);

    let calls = fs.get_calls();
    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File (2)");
        }
        _ => panic!("Should not happen"),
    }
}

#[test]
fn test_request_empty_lists_no_call() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // 空リストはいずれもジョブを投入しない（`request_*` はワーカーへ渡す前に同期で弾く）。
    // 待つ対象が無いため待ち合わせは不要だが、その代わりに「投入されなかったこと」を
    // 戻り値の `None` で直接押さえる。`fs.get_calls()` が空であることだけを見ていると、
    // ジョブが投入されていてもワーカーが動く前に読んだだけで緑になり得る。
    assert!(service.request_delete_items(vec![], None).is_none());
    assert!(
        service
            .request_copy_items(
                vec![],
                PathBuf::from("C:\\dst"),
                fs.clone(),
                None,
                Default::default(),
            )
            .is_none()
    );
    assert!(
        service
            .request_move_items(
                vec![],
                PathBuf::from("C:\\dst"),
                fs.clone(),
                None,
                Default::default(),
            )
            .is_none()
    );
    assert!(
        service
            .request_compress_items(
                vec![],
                fs.clone(),
                PathBuf::from("C:\\test.zip"),
                fs.clone(),
                CompressOptions::plain(ArchiveFormat::Zip),
            )
            .is_none()
    );

    let calls = fs.get_calls();
    // None of these should have resulted in a call to MockFileSystem
    assert!(
        calls.is_empty(),
        "Expected no calls for empty lists, but got {:?}",
        calls
    );
}

#[test]
fn test_job_manager_error_handling() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "fail".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);

    // Check notification for error
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Mock error: create_dir"
    );
}

#[test]
fn test_disk_full_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\full_disk");
    fs.set_error(target_path.clone(), "Disk is full".to_string());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "full_disk".to_string(),
        fs.clone(),
        None,
    );

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Disk is full"
    );
}

#[test]
fn test_permission_denied_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\protected");
    fs.set_error(target_path.clone(), "Permission denied".to_string());

    service.request_delete_items(local_sources(vec![target_path], &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Permission denied"
    );
}

#[test]
fn test_path_too_long_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let long_name = "a".repeat(300);
    let long_path = PathBuf::from("C:\\test\\".to_string() + &long_name);
    fs.set_error(long_path.clone(), "Path too long".to_string());

    service.request_create_dir(PathBuf::from("C:\\test"), long_name, fs.clone(), None);

    notifier.wait_for_completion(file_op::CREATE_DIR);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Path too long"
    );
}

#[test]
fn test_locked_file_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let locked_file = PathBuf::from("C:\\test\\locked.txt");
    fs.set_error(locked_file.clone(), "File is locked".to_string());

    service.request_delete_items(local_sources(vec![locked_file], &fs), None);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: File is locked"
    );
}

#[test]
fn test_error_notification_op_types_for_critical_ops() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    // Rename error
    service.request_rename(
        PathBuf::from("C:\\old.txt"),
        "new.txt".to_string(),
        crate::domain::file_system::RenameIntent::NewName,
        fs.clone(),
        None,
    );

    // Copy error
    service.request_copy_items(
        local_sources(vec![PathBuf::from("C:\\src.txt")], &fs),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
        Default::default(),
    );

    // Move error
    service.request_move_items(
        local_sources(vec![PathBuf::from("C:\\src.txt")], &fs),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
        Default::default(),
    );

    // 3 ジョブとも既定の Exclusive レーン（直列キュー）なので、投入順に完了する。
    // 通知の並びまで検証するため、op_type ではなく件数で待つ。
    notifier.wait_for_completion_count(3);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 3);

    assert_eq!(
        completions[0].0,
        crate::application::job_manager::file_op::RENAME
    );
    assert!(completions[0].1.is_err());

    assert_eq!(
        completions[1].0,
        crate::application::job_manager::file_op::COPY_ITEMS
    );
    assert!(completions[1].1.is_err());

    assert_eq!(
        completions[2].0,
        crate::application::job_manager::file_op::MOVE_ITEMS
    );
    assert!(completions[2].1.is_err());
}

#[test]
fn test_cancellation_behavior() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // 実行開始を通知し、キャンセルされるまでスピンするテスト用ジョブ。
    // 並行実行下でも決定的にキャンセルを観測できるようにする。
    struct SpinJob {
        started: Arc<AtomicBool>,
    }
    impl FileJob for SpinJob {
        fn op_type(&self) -> usize {
            crate::application::job_manager::file_op::DELETE_ITEMS
        }
        fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
            self.started.store(true, Ordering::SeqCst);
            while !ctx.cancellation_token.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            Err(AppError::OperationCancelled)
        }

        fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
            None
        }
    }

    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    let started = Arc::new(AtomicBool::new(false));
    let id = service.submit(Box::new(SpinJob {
        started: started.clone(),
    }));

    // ジョブが実行を開始するまで待つ（Exclusive ワーカーが取り出すまで）。
    while !started.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }

    // 実行中ジョブを JobId 指定でキャンセルする。
    service.request_cancel(id);

    // 完了通知が記録されるまで待つ。
    // （registry の削除は notify_complete より前に行われるため、通知の到達を待てば
    //   job_status は確実に `None` を返す）
    let mut waited = 0;
    loop {
        if notifier.completions.lock().unwrap().len() == 1 {
            break;
        }
        if waited >= 2000 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
        waited += 1;
    }

    // 完了（キャンセル）したジョブは registry から削除される（#450）。
    assert_eq!(service.job_status(id), None);

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    // OperationCancelled は notify_complete でそのまま Err として記録される。
    assert!(completions[0].1.is_err());
}
