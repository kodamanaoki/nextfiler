//! `ShortcutResolveJob` が `.url` の候補を**リンク先の実体**で確定させることの検証（#1055）。
//!
//! `cloud_location_for_url()` は URL の構文しか見ていないので、正規 URL がフォルダーか
//! ファイルかを決められない。ジョブがリンク先の FS へ `get_item()` を投げ、ディレクトリだと
//! 確認できたときだけ遷移対象として通す。確認できなければ `Unresolved`（＝`.url` 自体を
//! シェルへ委譲＝ブラウザ）へ落とす。

use crate::application::job_manager::{
    JobManager, NoopShortcutResolvedNotifier, ShortcutResolveJob, ShortcutResolvedNotifier,
    ShortcutResolvedPayload,
};
use crate::application::navigator::CloudFileSystems;
use crate::domain::shortcut::{ShortcutResolver, ShortcutTarget};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// 解決結果を固定する `ShortcutResolver` の差し替え。
struct StubResolver(ShortcutTarget);

impl ShortcutResolver for StubResolver {
    fn resolve(&self, _link_path: &Path) -> ShortcutTarget {
        self.0.clone()
    }
}

/// 完了通知を受け取る `ShortcutResolvedNotifier`。
struct CapturingNotifier(Mutex<mpsc::Sender<ShortcutTarget>>);

impl ShortcutResolvedNotifier for CapturingNotifier {
    fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload) {
        let _ = self.0.lock().unwrap().send(payload.target);
    }
}

/// `resolver` が返す候補をジョブへ通し、UI へ届く確定結果を返す。
/// `sharepoint_fs` を `Some` で渡すと SharePoint スロットへ投入する（＝ログイン済み相当）。
fn run_job(
    candidate: ShortcutTarget,
    sharepoint_fs: Option<Arc<MockFileSystem>>,
) -> ShortcutTarget {
    let cloud_fs = Arc::new(CloudFileSystems::new());
    if let Some(fs) = sharepoint_fs {
        cloud_fs.set_sharepoint(Some(fs));
    }
    let (tx, rx) = mpsc::channel();
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    jm.submit(Box::new(ShortcutResolveJob {
        pane_index: 0,
        view_id: crate::application::roles_updater::ViewId(1),
        link_path: std::path::PathBuf::from("C:\\link.url"),
        resolver: Arc::new(StubResolver(candidate)),
        cloud_fs,
        shortcut_notifier: Arc::new(CapturingNotifier(Mutex::new(tx))),
    }));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("解決完了が通知されるべき")
}

fn sharepoint(url: &str) -> VirtualPath {
    VirtualPath::SharePoint {
        url: url.to_string(),
    }
}

/// リンク先がディレクトリだと確認できたら遷移対象として通す。
#[test]
fn confirms_directory_target_against_link_filesystem() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";
    let fs = Arc::new(MockFileSystem::new(vec![url]));
    fs.mark_as_dir(std::path::PathBuf::from(url));

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Location(sharepoint(url)),
        "ディレクトリと確認できた候補は遷移対象のまま通すべき"
    );
}

/// **拡張子を持たないファイル**でも、実体がディレクトリでなければ従来経路へ落とす。
///
/// 以前は末尾セグメントの拡張子で推測していたため、`README` のようなファイルがフォルダーと
/// 誤判定されて遷移し、列挙エラーのトーストになっていた（ブラウザへ落ちなかった）。
#[test]
fn falls_back_when_link_target_is_a_file() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/README";
    // `mark_as_dir` しない ＝ `get_item()` はファイルとして返す。
    let fs = Arc::new(MockFileSystem::new(vec![url]));

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved,
        "拡張子が無くても実体がファイルならブラウザへ落とすべき"
    );
}

/// リンク先を引けない（項目が無い / API エラー）ときも従来経路へ落とす。無反応にしない。
#[test]
fn falls_back_when_link_target_cannot_be_read() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Gone";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved
    );
}

/// 対象サービスの FS が未投入（＝未ログイン）なら確認できないので従来経路へ落とす。
#[test]
fn falls_back_when_service_filesystem_is_absent() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), None),
        ShortcutTarget::Unresolved,
        "未ログインでは確認できないのでブラウザへ落とすべき"
    );
}

/// 共有リンクは `get_item()` で引けないため確認を飛ばし、URL の種別マーカーの判定を活かす。
/// ここで FS へ問い合わせると必ず失敗し、フォルダーの共有リンクが開けなくなる。
#[test]
fn skips_confirmation_for_sharing_links() {
    let target = sharepoint("https://contoso.sharepoint.com/:f:/s/Team/Ec_AbC123?e=xYz");
    // FS を投入しない＝問い合わせれば必ず失敗する状況でも通ること。
    assert_eq!(
        run_job(ShortcutTarget::Location(target.clone()), None),
        ShortcutTarget::Location(target),
        "共有リンクは実体確認を飛ばすべき"
    );
}

/// `.lnk` 由来の結果（ローカル参照先）は確認の対象外でそのまま通る。
#[test]
fn leaves_local_shortcut_results_untouched() {
    let dir = std::path::PathBuf::from("C:\\link_target");
    assert_eq!(
        run_job(ShortcutTarget::Directory(dir.clone()), None),
        ShortcutTarget::Directory(dir)
    );
    assert_eq!(run_job(ShortcutTarget::File, None), ShortcutTarget::File);
}

/// no-op 通知先が公開されていることの確認（ヘッドレス構成の回帰）。
#[test]
fn noop_notifier_is_constructible() {
    let _: Arc<dyn ShortcutResolvedNotifier> = Arc::new(NoopShortcutResolvedNotifier);
}
