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
    let token = AtomicBool::new(cancelled);
    run_job_with_token(fs, dest_dir, &[display_name], &token)
}

/// 呼び出し側が用意したキャンセルトークンでジョブを実行する（解決の**途中で**キャンセルされる
/// 状況を作るため）。対象は複数渡せる（#1427）。全項目が同じ `dest_dir` を持つ場合の薄い包み。
fn run_job_with_token(
    fs: Arc<dyn crate::domain::FileSystem>,
    dest_dir: &str,
    display_names: &[&str],
    token: &AtomicBool,
) -> Vec<DuplicateNameResolvedPayload> {
    run_job_multi_dest(
        fs,
        &display_names
            .iter()
            .map(|name| (dest_dir, *name))
            .collect::<Vec<_>>(),
        token,
    )
}

/// 項目ごとに違う `dest_dir` を持たせてジョブを実行する（#2261）。`items` は
/// `(複製先, 表示名)`。
fn run_job_multi_dest(
    fs: Arc<dyn crate::domain::FileSystem>,
    items: &[(&str, &str)],
    token: &AtomicBool,
) -> Vec<DuplicateNameResolvedPayload> {
    let notifier = Arc::new(CapturingNotifier::default());
    let job = DuplicateNameResolveJob {
        request: DuplicateNameResolveRequest {
            pane_index: 0,
            view_id: ViewId(1),
            items: items
                .iter()
                .map(|(dest_dir, name)| {
                    (
                        PathBuf::from(dest_dir).join(name),
                        name.to_string(),
                        crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(
                            dest_dir,
                        )),
                    )
                })
                .collect(),
            fs,
            series: None,
        },
        duplicate_name_notifier: notifier.clone(),
    };
    assert_eq!(job.op_type(), file_op::RESOLVE_DUPLICATE_NAME);
    // 進捗ダイアログを伴わない読み取り系。Exclusive レーンへ載せると、実行中のコピー等が
    // 終わるまで入力ダイアログが開かない。
    assert_eq!(job.lane(), JobLane::Concurrent);

    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(7),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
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
    assert_eq!(payloads[0].items.len(), 1);
    assert!(
        payloads[0].approved_listing.is_none(),
        "通常モードは承認済みにしない"
    );
    assert_eq!(payloads[0].items[0].new_name, "foo~2.txt");
    // 投入元の識別子と複製先はそのまま運ぶ（受信側の陳腐化判定と投入に要る）。
    assert_eq!(payloads[0].job_id, JobId::from_raw(7));
    assert_eq!(payloads[0].view_id, ViewId(1));
    assert_eq!(
        payloads[0].items[0].dest_dir,
        crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\dir"))
    );
    assert_eq!(payloads[0].items[0].display_name, "foo.txt");
    assert_eq!(
        payloads[0].items[0].source,
        PathBuf::from("C:\\dir").join("foo.txt")
    );
}

/// #2677: 連番モードは 1 項目を複製数ぶんの名前へ展開し、承認時点の一覧を運ぶ。
#[test]
fn series_mode_expands_one_item_into_count_names_and_is_pre_approved() {
    use crate::application::job_manager::DuplicateSeries;
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\a~1.txt",
        "C:\\dir\\a~2.txt",
    ]));
    let notifier = Arc::new(CapturingNotifier::default());
    let dest = crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\dir"));
    let job = DuplicateNameResolveJob {
        request: DuplicateNameResolveRequest {
            pane_index: 0,
            view_id: ViewId(1),
            items: vec![(
                PathBuf::from("C:\\dir").join("a.txt"),
                "a.txt".to_string(),
                dest.clone(),
            )],
            fs,
            series: Some(DuplicateSeries {
                first_name: "a~1.txt".to_string(),
                count: 3,
                listing: dest.clone(),
            }),
        },
        duplicate_name_notifier: notifier.clone(),
    };
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = NoopJobUiDelegate;
    let token = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: JobId::from_raw(7),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let payloads = notifier.0.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0].approved_listing.as_ref(),
        Some(&dest),
        "連番の結果は承認済みで、承認時点の一覧を運ぶ"
    );
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(names, vec!["a~1.txt", "a~3.txt", "a~4.txt"]);
    for item in &payloads[0].items {
        assert_eq!(item.source, PathBuf::from("C:\\dir").join("a.txt"));
        assert_eq!(item.display_name, "a.txt");
        assert_eq!(item.dest_dir, dest);
    }
}

/// #1427: 複数対象の名前は**1 回の要求で**まとめて解決し、要求と同順で返すこと。
///
/// バッチ内で名前がぶつからないことも同時に見る——`foo.txt` と `foo~1.txt` はどちらも
/// 実在するので、1 件ずつ独立に解決すると両方 `foo~2.txt` になる（採番の確保集合を外すと
/// ここが赤になる）。
#[test]
fn resolves_all_requested_names_in_order_without_collision() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\foo.txt",
        "C:\\dir\\foo~1.txt",
        "C:\\dir\\bar.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_with_token(fs, "C:\\dir", &["foo.txt", "foo~1.txt", "bar.txt"], &token);
    assert_eq!(payloads.len(), 1, "通知は 1 回にまとめること");
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(names, vec!["foo~2.txt", "foo~3.txt", "bar~1.txt"]);
    // 表示名と複製元は要求のものがそのまま対応して返ること（対応がずれると別の項目を複製する）。
    let sources: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.display_name.as_str())
        .collect();
    assert_eq!(sources, vec!["foo.txt", "foo~1.txt", "bar.txt"]);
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
    assert_eq!(payloads[0].items[0].new_name, "foo~2.txt");
}

/// 1 回目の `exists` でキャンセルを立て、問い合わせ回数を数える FS。
///
/// 「解決の**途中で**ユーザーが移動した」状況を決定的に作るための細工。
struct CancelOnFirstExists {
    inner: MockFileSystem,
    token: Arc<AtomicBool>,
    calls: std::sync::atomic::AtomicUsize,
}

impl crate::domain::FileSystem for CancelOnFirstExists {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), crate::domain::error::AppError> {
        self.inner.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &std::path::Path) -> bool {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.token.store(true, std::sync::atomic::Ordering::Relaxed);
        self.inner.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
        self.inner.list_drives()
    }

    fn get_item(
        &self,
        path: &std::path::Path,
    ) -> Result<crate::domain::FileItem, crate::domain::error::AppError> {
        self.inner.get_item(path)
    }

    fn open_read(
        &self,
        path: &std::path::Path,
    ) -> Result<Box<dyn std::io::Read + Send>, crate::domain::error::AppError> {
        self.inner.open_read(path)
    }

    /// 階層パス系として扱わせる（`name_exists` が `exists` へ落ちる経路を通す）。
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        None
    }
}

#[test]
fn cancellation_stops_further_probes_mid_search() {
    // 採番は空き番号が見つかるまで `foo~1`, `foo~2` … を 1 つずつ潰す。開始時にしか
    // キャンセルを見ないと、捨てたジョブが残りの往復（クラウドでは同期 HTTP）を最後まで
    // 続けてしまう。1 回目の問い合わせでキャンセルが立ったら、そこで探索を止めること。
    let token = Arc::new(AtomicBool::new(false));
    let fs = Arc::new(CancelOnFirstExists {
        inner: MockFileSystem::new(vec![
            "C:\\dir\\foo.txt",
            "C:\\dir\\foo~1.txt",
            "C:\\dir\\foo~2.txt",
            "C:\\dir\\foo~3.txt",
            "C:\\dir\\foo~4.txt",
        ]),
        token: token.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let payloads = run_job_with_token(fs.clone(), "C:\\dir", &["foo.txt"], &token);

    assert_eq!(
        fs.calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "キャンセル後は問い合わせを続けないこと（空き番号まで潰し続けてはいけない）"
    );
    assert!(
        payloads.is_empty(),
        "打ち切った探索の結果を通知してはいけない"
    );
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

/// #2261: 宛先が違う項目どうしは**別々に**予約集合を持つこと。1 つの予約集合で畳むと、
/// 別フォルダーの同名どうしが互いを避け合って片方が余計に採番されてしまう
/// （`a.txt` が両方とも `a~1.txt` のはずが、片方だけ `a~2.txt` になる）。
#[test]
fn names_are_resolved_per_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir1\\a.txt",
        "C:\\dir2\\a.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_multi_dest(fs, &[("C:\\dir1", "a.txt"), ("C:\\dir2", "a.txt")], &token);

    assert_eq!(payloads.len(), 1);
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["a~1.txt", "a~1.txt"],
        "別の宛先どうしは互いの採番を避け合わないこと"
    );
}

/// #2261: 既存名の判定（`name_exists`）は**その項目自身の**複製先に対して行うこと。他の項目
/// の宛先を使って判定すると、まだ何も無い側の宛先にまで既存物の採番がにじむ。
#[test]
fn existence_is_asked_against_each_items_own_parent() {
    // dir1 には `a.txt` と `a~1.txt` が既にある（次は `a~2.txt`）。
    // dir2 には `a.txt` しかない（次は `a~1.txt`）。
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir1\\a.txt",
        "C:\\dir1\\a~1.txt",
        "C:\\dir2\\a.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_multi_dest(fs, &[("C:\\dir1", "a.txt"), ("C:\\dir2", "a.txt")], &token);

    assert_eq!(payloads.len(), 1);
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["a~2.txt", "a~1.txt"],
        "各項目は自分の複製先だけを見て採番すること"
    );
}
