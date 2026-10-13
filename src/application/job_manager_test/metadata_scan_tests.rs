//! メタデータ全件走査ジョブ（`MetadataScanJob`、#1385）。
//!
//! 見るのは**ジョブとしての振る舞い**——結果を完了時に 1 回だけ通知すること、解決に失敗した項目も
//! 「値なし」として結果に載せること（載せないと未走査のまま残り、完了のたびに再走査が投入され
//! 続ける）、そして**キャンセルされたら何も通知しない**こと。

use super::super::*;
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue, ViewId};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileType, ProgressInfo};
use crate::domain::item_metadata::ItemMetadata;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 通知を記録するテスト用 `MetadataScanNotifier`。
#[derive(Default)]
struct RecordingNotifier {
    seen: Mutex<Vec<MetadataScanCompletion>>,
}

impl MetadataScanNotifier for RecordingNotifier {
    fn notify_metadata_scanned(&self, completion: MetadataScanCompletion) {
        self.seen.lock().unwrap().push(completion);
    }
}

/// 名前から結果を決めるリゾルバ。`boom` は解決に失敗する。`cancel_after` を指定すると、その名前を
/// 解決した時点でキャンセルトークンを立てる（走査の途中での取り消しを作る）。
struct ScriptedResolver {
    cancel_after: Option<&'static str>,
    token: Arc<AtomicBool>,
    asked: Mutex<Vec<(String, RoleKind)>>,
}

impl RoleResolver for ScriptedResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        self.asked.lock().unwrap().push((item.name.clone(), kind));
        if self.cancel_after == Some(item.name.as_str()) {
            self.token.store(true, Ordering::Relaxed);
        }
        if item.name == "boom" {
            return Err(AppError::OperationCancelled);
        }
        let meta = ItemMetadata {
            title: Some(item.name.clone()),
            ..Default::default()
        };
        Ok(RoleValue::Metadata(Some(Arc::new(meta))))
    }
}

fn target(stable_id: usize, name: &str) -> MetadataScanTarget {
    MetadataScanTarget {
        stable_id,
        source_path: PathBuf::from(format!(r"C:\{name}")),
        item: RoleItem {
            index: stable_id,
            path: PathBuf::from(format!(r"C:\{name}")),
            file_type: FileType::File,
            name: name.to_string(),
            is_virtual: false,
            thumb_size: 0,
            entry_fs: None,
        },
        modified: None,
    }
}

fn run(job: &dyn FileJob, token: &AtomicBool) -> Result<(), AppError> {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &|_| {};
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(41),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

fn scan_job(
    token: &Arc<AtomicBool>,
    cancel_after: Option<&'static str>,
    names: &[&str],
) -> (
    MetadataScanJob,
    Arc<RecordingNotifier>,
    Arc<ScriptedResolver>,
) {
    let notifier = Arc::new(RecordingNotifier::default());
    let resolver = Arc::new(ScriptedResolver {
        cancel_after,
        token: token.clone(),
        asked: Mutex::new(Vec::new()),
    });
    let job = MetadataScanJob {
        view_id: ViewId(9),
        targets: names
            .iter()
            .enumerate()
            .map(|(i, n)| target(i + 10, n))
            .collect(),
        resolver: resolver.clone(),
        notifier: notifier.clone(),
    };
    (job, notifier, resolver)
}

/// 全対象を `RoleKind::Metadata` で解決し、結果を**完了時に 1 回だけ**・投入順で通知する。失敗した
/// 項目も「値なし」で結果に載る。読み取り専用なので Concurrent レーン・汎用経路には載せない。
#[test]
fn scan_job_notifies_once_with_every_target_in_order() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, resolver) = scan_job(&token, None, &["a", "boom", "c"]);

    assert_eq!(job.op_type(), file_op::METADATA_SCAN);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::METADATA_SCAN),
        file_op::CompletionRoute::Dedicated,
        "汎用経路に載せると完了で全ペイン再列挙が走り、走査が再投入される"
    );
    assert!(run(&job, &token).is_ok());

    let seen = notifier.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "途中で小分けに配らない");
    let done = &seen[0];
    assert_eq!(done.job_id, JobId::from_raw(41));
    assert_eq!(done.view_id, ViewId(9));
    let ids: Vec<usize> = done.results.iter().map(|r| r.stable_id).collect();
    assert_eq!(ids, vec![10, 11, 12], "安定 ID は投入順のまま");
    let titles: Vec<Option<&str>> = done
        .results
        .iter()
        .map(|r| r.metadata.as_ref().and_then(|m| m.title.as_deref()))
        .collect();
    assert_eq!(
        titles,
        vec![Some("a"), None, Some("c")],
        "失敗した項目は値なし（結果に載せないと未走査のまま残る）"
    );
    assert!(
        resolver
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(_, kind)| *kind == RoleKind::Metadata)
    );
}

/// 走査の途中で取り消されたら何も通知しない。**項目ごと**に確認するので、取り消し後の項目は
/// 解決もされない。
#[test]
fn a_cancelled_scan_notifies_nothing_and_stops_resolving() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, resolver) = scan_job(&token, Some("b"), &["a", "b", "c", "d"]);

    assert!(run(&job, &token).is_ok());

    assert!(
        notifier.seen.lock().unwrap().is_empty(),
        "キャンセルされた走査の結果を配ると、移動後の一覧へ値が載る"
    );
    let asked: Vec<String> = resolver
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    assert_eq!(asked, vec!["a", "b"], "取り消し後の項目は読まない");
}

/// 最後の項目の解決中に取り消されても通知しない（ループを抜けた後の確認）。実行前に取り消された
/// 走査は 1 件も解決しない。
#[test]
fn a_scan_cancelled_during_the_last_item_or_before_start_notifies_nothing() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, _) = scan_job(&token, Some("z"), &["a", "z"]);
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());

    let token = Arc::new(AtomicBool::new(true));
    let (job, notifier, resolver) = scan_job(&token, None, &["a"]);
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());
    assert!(resolver.asked.lock().unwrap().is_empty());
}

// ─── InfoMetadataJob（詳細タブ, #1507）────────────────────────────────────

#[derive(Default)]
struct InfoRecorder {
    seen: Mutex<Vec<InfoMetadataPayload>>,
}

impl InfoMetadataNotifier for InfoRecorder {
    fn notify_info_metadata(&self, payload: InfoMetadataPayload) {
        self.seen.lock().unwrap().push(payload);
    }
}

fn info_job(
    token: &Arc<AtomicBool>,
    cancel_after: Option<&'static str>,
    name: &str,
) -> (InfoMetadataJob, Arc<InfoRecorder>) {
    let notifier = Arc::new(InfoRecorder::default());
    let job = InfoMetadataJob {
        target: crate::application::preview::PreviewTarget(7),
        item: target(0, name).item,
        resolver: Arc::new(ScriptedResolver {
            cancel_after,
            token: token.clone(),
            asked: Mutex::new(Vec::new()),
        }),
        notifier: notifier.clone(),
    };
    (job, notifier)
}

/// 詳細タブのジョブは `INFO_METADATA`（Concurrent・専用経路）で、結果を世代つきで 1 回通知する。
/// 失敗しても「値なし」で通知する。
#[test]
fn info_metadata_job_notifies_with_generation() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier) = info_job(&token, None, "a");
    assert_eq!(job.op_type(), file_op::INFO_METADATA);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &token).is_ok());
    {
        let seen = notifier.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].job_id, JobId::from_raw(41));
        assert_eq!(
            seen[0].target,
            crate::application::preview::PreviewTarget(7)
        );
        assert_eq!(
            seen[0].metadata.as_ref().and_then(|m| m.title.as_deref()),
            Some("a")
        );
    }

    let (job, notifier) = info_job(&token, None, "boom");
    assert!(run(&job, &token).is_ok());
    let seen = notifier.seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "失敗しても通知する（詳細が読み込み前のまま残らない）"
    );
    assert!(seen[0].metadata.is_none());
}

/// 詳細タブのジョブの完了は専用経路。汎用経路に載せると完了で一覧の再取得 → 選択リセット → 再投入の
/// ループになる（#795 と同じ）。
#[test]
fn info_metadata_completion_route_is_dedicated() {
    assert_eq!(
        file_op::completion_route(file_op::INFO_METADATA),
        file_op::CompletionRoute::Dedicated
    );
}

/// 実行前・解決中に取り消されたら通知しない。
#[test]
fn a_cancelled_info_metadata_job_notifies_nothing() {
    let token = Arc::new(AtomicBool::new(true));
    let (job, notifier) = info_job(&token, None, "a");
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());

    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier) = info_job(&token, Some("a"), "a");
    assert!(run(&job, &token).is_ok());
    assert!(
        notifier.seen.lock().unwrap().is_empty(),
        "解決中に取り消された結果は捨てる"
    );
}
