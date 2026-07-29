//! `DuplicateNameResolveJob` の検証（#1087）。
//!
//! 複製の一意名解決は UI スレッドから外してある。判定（`name_exists`）はクラウド FS で
//! `block_on_async` の同期 HTTP になり、既存の `foo~1`, `foo~2` … を 1 つずつ潰す探索なので、
//! 同じ項目を繰り返し複製するほど往復が増えるため。ここではジョブが
//!
//! - FS 能力に応じた判定（階層系は `exists`、フラット ID 系は `resolve_existing`）で採番すること
//! - 陳腐化した要求（キャンセル済み）では通知しないこと
//!
//! を見る。名前の生成規則そのものは `application::unique_name` のテストが持つ。

use crate::application::job_manager::{
    DuplicateNameResolveJob, DuplicateNameResolveRequest, DuplicateNameResolvedNotifier,
    DuplicateNameResolvedPayload, FileJob, JobContext, JobId, JobLane, file_op,
};
use crate::application::roles_updater::ViewId;
use crate::domain::job_ui::NoopJobUiDelegate;
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// 完了通知を受け取る `DuplicateNameResolvedNotifier`。
#[derive(Default)]
struct CapturingNotifier(Mutex<Vec<DuplicateNameResolvedPayload>>);

impl DuplicateNameResolvedNotifier for CapturingNotifier {
    fn notify_duplicate_name_resolved(&self, payload: DuplicateNameResolvedPayload) {
        self.0.lock().unwrap().push(payload);
    }
}

fn noop_progress(_: crate::domain::file_system::ProgressInfo) {}

/// ジョブを単体で（ワーカースレッドを介さず）実行し、UI へ届いたペイロードを返す。
fn run_job(
    fs: Arc<dyn crate::domain::FileSystem>,
    dest_dir: &str,
    display_name: &str,
    cancelled: bool,
) -> Vec<DuplicateNameResolvedPayload> {
    let notifier = Arc::new(CapturingNotifier::default());
    let job = DuplicateNameResolveJob {
        request: DuplicateNameResolveRequest {
            pane_index: 0,
            view_id: ViewId(1),
            source: PathBuf::from(dest_dir).join(display_name),
            display_name: display_name.to_string(),
            dest_dir: PathBuf::from(dest_dir),
            fs,
        },
        duplicate_name_notifier: notifier.clone(),
    };
    assert_eq!(job.op_type(), file_op::RESOLVE_DUPLICATE_NAME);
    // 進捗ダイアログを伴わない読み取り系。Exclusive レーンへ載せると、実行中のコピー等が
    // 終わるまで入力ダイアログが開かない。
    assert_eq!(job.lane(), JobLane::Concurrent);

    let token = AtomicBool::new(cancelled);
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(7),
        progress,
        cancellation_token: &token,
        ui: &ui,
        transfer_undo: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let mut captured = notifier.0.lock().unwrap();
    std::mem::take(&mut *captured)
}

#[test]
fn resolves_next_free_name_on_hierarchical_fs() {
    // 階層系（ローカル/Dropbox/SMB）は `exists` で判定する。既存の `foo~1.txt` を避けること。
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\foo.txt",
        "C:\\dir\\foo~1.txt",
    ]));
    let payloads = run_job(fs, "C:\\dir", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].unique_name, "foo~2.txt");
    // 投入元の識別子と複製先はそのまま運ぶ（受信側の陳腐化判定と投入に要る）。
    assert_eq!(payloads[0].job_id, JobId::from_raw(7));
    assert_eq!(payloads[0].view_id, ViewId(1));
    assert_eq!(payloads[0].dest_dir, PathBuf::from("C:\\dir"));
    assert_eq!(payloads[0].display_name, "foo.txt");
}

#[test]
fn resolves_name_on_flat_id_cloud_via_resolve_existing() {
    // #774: フラット ID 系（Box/GD）は合成パスが有効な id にならず `exists` が常に false を
    // 返す。`name_exists` 経由なら `resolve_existing` で既存同名を検知して採番できること
    // （#1087 以前は presentation 側に同じ判定が書き写されていた）。
    let fs = Arc::new(
        MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["foo.txt", "foo~1.txt"]),
    );
    let payloads = run_job(fs, "box://0", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].unique_name, "foo~2.txt");
}

#[test]
fn cancelled_request_notifies_nothing() {
    // 解決中にユーザーが別の場所へ移動したら結果は捨てる。通知すると、今いる場所と無関係な
    // 項目の複製ダイアログが後から突然開く。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir\\foo.txt"]));
    let payloads = run_job(fs, "C:\\dir", "foo.txt", true);
    assert!(payloads.is_empty(), "キャンセル済みの要求は通知しないべき");
}

#[test]
fn resolution_runs_on_the_job_not_the_caller() {
    // 判定が FS へ届いていること（＝解決がジョブの中で起きていること）を呼び出し記録で見る。
    // ここが空なら解決は別のどこか（UI スレッド）で済まされている。
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir\\foo.txt"]));
    let calls_before = fs.get_calls().len();
    let payloads = run_job(fs.clone(), "C:\\dir", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert!(
        fs.get_calls().len() > calls_before,
        "一意名の判定は FS への問い合わせを伴うべき"
    );
}
