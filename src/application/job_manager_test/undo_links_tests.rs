//! リンク作成の Undo ジョブ（`UndoLinksJob`, #2369）。
//!
//! 控え（`LinkIdentity`）と今の項目の照合結果ごとに、ごみ箱へ送る・送らない、`links.settled` へ
//! 入れる・入れない、返すエラーが決まることを、投入口（`request_undo_create_links`）から確かめる。

use super::super::*;
use crate::domain::link::LinkIdentity;
use crate::tests::mocks::GetItemStep::{Created, Fail, NotFound};
use crate::tests::mocks::{
    CallLog, CapturingFileOperationNotifier, FixedChoiceDelegate, MockFileSystem,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

fn at(s: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(s)
}

/// 作成日時が `secs` 秒の項目から取った控え。
fn identity(secs: u64) -> LinkIdentity {
    let probe = MockFileSystem::new(vec![]);
    probe.script_get_item(PathBuf::from("C:\\probe"), vec![Created(at(secs))]);
    LinkIdentity::of(&probe.get_item(&PathBuf::from("C:\\probe")).unwrap())
        .expect("日時のある項目から控えが取れる")
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("C:\\dst\\{name}"))
}

struct Run {
    /// 完了通知（`Ok` か、エラー文言）。
    result: Result<(), String>,
    info: TransferUndoInfo,
    deleted_calls: Vec<Vec<PathBuf>>,
}

fn run(fs: &Arc<MockFileSystem>, items: Vec<(PathBuf, Option<LinkIdentity>)>) -> Run {
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let ui: Arc<dyn crate::domain::job_ui::JobUiDelegate> = Arc::new(FixedChoiceDelegate(
        crate::domain::job_ui::OverwriteChoice::Overwrite,
    ));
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
    let dest_fs: Arc<dyn FileSystem> = fs.clone();
    mgr.request_undo_create_links(items, dest_fs, None)
        .expect("項目があれば投入される");
    notifier.wait_for_completion(file_op::DELETE_ITEMS);
    let result = notifier
        .completions
        .lock()
        .unwrap()
        .last()
        .expect("完了通知")
        .1
        .clone();
    let info = notifier
        .transfer_undos
        .lock()
        .unwrap()
        .last()
        .cloned()
        .flatten()
        .expect("実績は成否に関わらず載る");
    let deleted_calls = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p),
            _ => None,
        })
        .collect();
    Run {
        result,
        info,
        deleted_calls,
    }
}

/// 控えと同じ項目なら、ごみ箱へ送って片付いた扱いにする。照合が常に「不一致」になる・送らずに
/// 終わる・settled へ入れ損ねる退行で落ちる。
#[test]
fn same_identity_after_recovery_is_trashed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert_eq!(r.result, Ok(()));
    assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    assert_eq!(r.info.deleted_paths, vec![path("a.txt")]);
}

/// 別の項目に入れ替わっていたら消さない（他人の項目を消さない）。片付いた扱いで、エラーは
/// `replaced` に名前を載せる。照合を飛ばして消す退行で落ちる。
#[test]
fn replaced_item_is_not_deleted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(3))]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    let message = r.result.expect_err("Err で終わること");
    assert!(
        message.contains("replaced by another item: a.txt") && !message.contains("checked"),
        "{message}"
    );
}

/// 照会が失敗したら消さず、settled にも入れない（接続が戻ってから再度 Undo できるよう
/// Undo 側に残す）。エラーは `held` に名前を載せる。判定不能を「無い」扱いで片付ける退行で落ちる。
#[test]
fn unknown_is_held() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Fail("network".into())]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert!(r.info.links.settled.is_empty());
    let message = r.result.expect_err("Err で終わること");
    assert!(
        message.contains("could not be checked: a.txt") && !message.contains("replaced"),
        "{message}"
    );
}

/// 確かに無いなら削除を呼ばずに片付いた扱いにする（エラーにもしない）。無いものを削除へ
/// 渡して失敗させる退行・settled へ入れ損ねる退行で落ちる。
#[test]
fn absent_is_settled_without_delete() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![NotFound]);
    let r = run(&fs, vec![(path("a.txt"), Some(identity(2)))]);
    assert_eq!(r.result, Ok(()));
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
}

/// 控えが無い項目は照合せず従来どおり削除する——今の項目が何であっても、照会が失敗しても。
/// 控えの取れなかった通常作成のリンクを Undo できなくする退行で落ちる。
#[test]
fn no_identity_is_deleted_as_before() {
    for step in [Created(at(9)), Fail("network".into())] {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        fs.script_get_item(path("a.txt"), vec![step]);
        let r = run(&fs, vec![(path("a.txt"), None)]);
        assert_eq!(r.result, Ok(()));
        assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
        assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    }
}

/// 控えが無くても、確かに無いなら削除を呼ばずに片付いた扱いにする（セルフレビュー M1）。
/// 投入前の存在確認を外したので、無いものを削除へ渡すと失敗で終わって片付かず、記録が
/// undo の先頭で失敗し続ける（#561 の詰まり）退行で落ちる。
#[test]
fn absent_without_identity_is_settled_without_delete() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![NotFound]);
    let r = run(&fs, vec![(path("a.txt"), None)]);
    assert_eq!(r.result, Ok(()));
    assert!(r.deleted_calls.is_empty(), "{:?}", r.deleted_calls);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
}

/// 削除そのものが失敗したら、その失敗を返し、消えなかった項目は settled に入れない（記録に残し
/// 次の Undo で再び照合する）。保留した項目も settled に入らない。失敗した削除を片付いた扱いに
/// する・削除の失敗を入れ替わり／保留の文言で覆い隠す退行で落ちる。
#[test]
fn a_failed_delete_is_reported_and_not_settled() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dst\\a.txt"]));
    fs.set_error(path("a.txt"), "in use".to_string());
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    fs.script_get_item(path("b.txt"), vec![Fail("network".into())]);
    let r = run(
        &fs,
        vec![
            (path("a.txt"), Some(identity(2))),
            (path("b.txt"), Some(identity(2))),
        ],
    );
    let message = r.result.expect_err("Err で終わること");
    assert!(message.contains("in use"), "{message}");
    assert!(
        r.info.links.settled.is_empty(),
        "{:?}",
        r.info.links.settled
    );
}

/// 一致 1 件と判定不能 1 件の混在: 一致分だけを送り、settled は一致分のみ、エラーは held。
/// 1 件の判定不能で全件を止める・全件を送る退行で落ちる。
#[test]
fn a_mix_deletes_only_the_confirmed_one() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(path("a.txt"), vec![Created(at(2))]);
    fs.script_get_item(path("b.txt"), vec![Fail("network".into())]);
    let r = run(
        &fs,
        vec![
            (path("a.txt"), Some(identity(2))),
            (path("b.txt"), Some(identity(2))),
        ],
    );
    assert_eq!(r.deleted_calls, vec![vec![path("a.txt")]]);
    assert_eq!(r.info.links.settled, vec![path("a.txt")]);
    let message = r.result.expect_err("Err で終わること");
    assert!(message.contains("could not be checked: b.txt"), "{message}");
}
