//! `ShortcutResolveJob` が `.url` の候補を**リンク先の実体**で確定させることの検証
//! （#1055 / #1063）。
//!
//! `cloud_location_for_url()` は URL の構文しか見ていないので、正規 URL がフォルダーか
//! ファイルかを決められない。ジョブがリンク先の FS へ `get_item()` を投げ、ディレクトリなら
//! 遷移対象（`Location`）、ファイルなら外部で開く URI つき（`CloudFile`）へ確定させる。
//! どちらも確定できなければ `Unresolved`（＝`.url` 自体をシェルへ委譲＝ブラウザー）へ落とす。

use crate::application::job_manager::{
    JobManager, LinkSubject, NoopShortcutResolvedNotifier, ShortcutResolveJob,
    ShortcutResolveRequest, ShortcutResolvedNotifier, ShortcutResolvedPayload,
};
use crate::application::navigator::CloudFileSystems;
use crate::domain::file_system::FileSystem;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

/// リンクファイルをどちらの入口で解決したか（#1062）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveEntry {
    /// パスをそのままシェル API へ渡す経路（ローカル）。
    Local,
    /// `open_read()` → 一時ファイル経由の経路（クラウド／アーカイブ／リモート）。
    Remote,
}

/// 解決結果を固定し、どちらの入口が呼ばれたかを記録する `ShortcutResolver` の差し替え。
struct StubResolver {
    target: ShortcutTarget,
    entry: Mutex<Option<ResolveEntry>>,
}

impl StubResolver {
    fn new(target: ShortcutTarget) -> Self {
        Self {
            target,
            entry: Mutex::new(None),
        }
    }
}

impl ShortcutResolver for StubResolver {
    fn resolve(&self, _link_path: &Path) -> ShortcutTarget {
        *self.entry.lock().unwrap() = Some(ResolveEntry::Local);
        self.target.clone()
    }

    fn resolve_remote(
        &self,
        _fs: &dyn FileSystem,
        _link_path: &Path,
        _kind: LinkKind,
    ) -> ShortcutTarget {
        *self.entry.lock().unwrap() = Some(ResolveEntry::Remote);
        self.target.clone()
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
    // `.url` の置き場所はローカル（シェル能力あり）＝ 従来どおりパスを直接解決する経路。
    let source_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    run_job_on(candidate, sharepoint_fs, source_fs).0
}

/// `source_fs`（リンクファイルの置き場所）を指定してジョブを走らせ、
/// `(確定結果, 使われた解決の入口)` を返す。
fn run_job_on(
    candidate: ShortcutTarget,
    sharepoint_fs: Option<Arc<MockFileSystem>>,
    source_fs: Arc<MockFileSystem>,
) -> (ShortcutTarget, Option<ResolveEntry>) {
    let cloud_fs = Arc::new(CloudFileSystems::new());
    if let Some(fs) = sharepoint_fs {
        cloud_fs.set_sharepoint(Some(fs));
    }
    let (tx, rx) = mpsc::channel();
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let resolver = Arc::new(StubResolver::new(candidate));
    jm.submit(Box::new(ShortcutResolveJob {
        request: ShortcutResolveRequest {
            pane_index: 0,
            view_id: crate::application::roles_updater::ViewId(1),
            link_path: std::path::PathBuf::from("C:\\link.url"),
            link_name: "link.url".to_string(),
            subject: LinkSubject::File(LinkKind::Internet),
            source_fs,
        },
        resolver: resolver.clone(),
        cloud_fs,
        shortcut_notifier: Arc::new(CapturingNotifier(Mutex::new(tx))),
    }));
    let target = rx
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("解決完了が通知されるべき");
    let entry = *resolver.entry.lock().unwrap();
    (target, entry)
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

/// リンク先がファイルなら、**外部で開く URI まで確定させて**返す（#1063）。
///
/// Office 対象拡張子で直リンクが取れるので、ブラウザーのダウンロードではなくデスクトップ
/// Office の URI になる（ペイン内で同じファイルを Enter したときと同じ結果）。
#[test]
fn resolves_office_file_target_to_desktop_office_uri() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    // `mark_as_dir` しない ＝ `get_item()` はファイルとして返す。
    let fs = Arc::new(MockFileSystem::new(vec![url]).web_openable());
    fs.document_urls
        .lock()
        .unwrap()
        .insert(std::path::PathBuf::from(url), url.to_string());

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::CloudFile {
            location: sharepoint(url),
            uri: format!("ms-excel:ofe|u|{url}"),
        },
        "Office 対象のリンク先はデスクトップ Office の URI にするべき"
    );
}

/// Office 対象外の拡張子はブラウザー URL で開く（#1063）。
#[test]
fn resolves_non_office_file_target_to_browser_url() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/spec.pdf";
    let browser = "https://contoso.sharepoint.com/sites/Team/view/spec.pdf";
    let fs = Arc::new(MockFileSystem::new(vec![url]).web_openable());
    fs.browser_urls
        .lock()
        .unwrap()
        .insert(std::path::PathBuf::from(url), browser.to_string());

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::CloudFile {
            location: sharepoint(url),
            uri: browser.to_string(),
        }
    );
}

/// **拡張子を持たないファイル**も、実体がファイルならファイルとして扱う（#1063）。
///
/// 以前は末尾セグメントの拡張子で推測していたため、`README` のようなファイルがフォルダーと
/// 誤判定されて遷移し、列挙エラーのトーストになっていた。実体で分けるので拡張子は要らない。
#[test]
fn resolves_extensionless_file_target_as_file() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/README";
    let browser = "https://contoso.sharepoint.com/sites/Team/view/README";
    let fs = Arc::new(MockFileSystem::new(vec![url]).web_openable());
    fs.browser_urls
        .lock()
        .unwrap()
        .insert(std::path::PathBuf::from(url), browser.to_string());

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::CloudFile {
            location: sharepoint(url),
            uri: browser.to_string(),
        },
        "拡張子が無くても実体がファイルならファイルとして開くべき"
    );
}

/// リンク先はファイルだが URL を引けないときは従来経路へ落とす（無反応にしない）。
#[test]
fn falls_back_when_file_target_has_no_url() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    // web_openable だが URL 未登録 ＝ `document_url()` / `browser_url()` とも失敗する。
    let fs = Arc::new(MockFileSystem::new(vec![url]).web_openable());

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved
    );
}

/// Web URL 能力を持たない FS のファイルも従来経路へ落とす。
#[test]
fn falls_back_when_link_filesystem_is_not_web_openable() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    let fs = Arc::new(MockFileSystem::new(vec![url]));

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved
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
        "未ログインでは確認できないのでブラウザーへ落とすべき"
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

/// リンクファイルの**置き場所**でどちらの入口を使うかが決まる（#1062）。
///
/// 判定は「開く」の振り分けと同じ `as_shell_actionable()`。シェル能力を持たない FS
/// （クラウド／WebDAV／FTP／SFTP／アーカイブ）でパスを直接シェル API へ渡すと必ず失敗し、
/// リモート上の `.lnk` がショートカットとして機能しない。
#[test]
fn chooses_resolve_entry_by_source_filesystem_capability() {
    let local = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, local).1,
        Some(ResolveEntry::Local),
        "シェルへパスを渡せる FS はそのまま解決するべき"
    );

    // クラウド相当（シェル能力なし・Web URL 能力あり）。
    let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, cloud).1,
        Some(ResolveEntry::Remote),
        "クラウド上のリンクファイルは一時ファイル経由で解決するべき"
    );

    // アーカイブ相当（どちらの能力も無い）。
    let archive = Arc::new(MockFileSystem::new(vec![]));
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, archive).1,
        Some(ResolveEntry::Remote),
        "アーカイブ内のリンクファイルも一時ファイル経由で解決するべき"
    );
}

/// リモート経路の結果（`LocalFile`）は `.url` の確定処理の対象外でそのまま通る（#1062）。
#[test]
fn leaves_remote_shortcut_file_results_untouched() {
    let target = std::path::PathBuf::from("C:\\link_target\\app.exe");
    let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
    assert_eq!(
        run_job_on(ShortcutTarget::LocalFile(target.clone()), None, cloud).0,
        ShortcutTarget::LocalFile(target)
    );
}

/// SFTP 上のシンボリックリンクの行を解決ジョブへ通し、`(確定結果, 解決器が呼ばれたか, 運ばれた行)`
/// を返す（#2879）。`fs` はリンクの置き場所（シェル能力なし）。
fn run_symlink_job(
    fs: Arc<MockFileSystem>,
    link: &str,
) -> (
    ShortcutTarget,
    Option<ResolveEntry>,
    Option<crate::domain::FileItem>,
) {
    let (tx, rx) = mpsc::channel();
    struct PayloadNotifier(Mutex<mpsc::Sender<ShortcutResolvedPayload>>);
    impl ShortcutResolvedNotifier for PayloadNotifier {
        fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload) {
            let _ = self.0.lock().unwrap().send(payload);
        }
    }
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let resolver = Arc::new(StubResolver::new(ShortcutTarget::Unresolved));
    let row = crate::domain::FileItem::new(
        "link".to_string(),
        std::path::PathBuf::from(link),
        crate::domain::FileType::Symlink,
        8,
        None,
        0,
    );
    jm.submit(Box::new(ShortcutResolveJob {
        request: ShortcutResolveRequest {
            pane_index: 0,
            view_id: crate::application::roles_updater::ViewId(1),
            link_path: std::path::PathBuf::from(link),
            link_name: "link".to_string(),
            subject: LinkSubject::Symlink(row),
            source_fs: fs,
        },
        resolver: resolver.clone(),
        cloud_fs: Arc::new(CloudFileSystems::new()),
        shortcut_notifier: Arc::new(PayloadNotifier(Mutex::new(tx))),
    }));
    let payload = rx
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("解決完了が通知されるべき");
    let entry = *resolver.entry.lock().unwrap();
    (payload.target, entry, payload.symlink_item)
}

/// シンボリックリンクは**置き場所の FS にたどらせて**種別を決める（#2879）。参照先がフォルダーなら
/// リンク行そのものへ入る指示（`LinkedDirectory`）を返し、行を UI へ持ち帰る。リンクファイル用の
/// 解決器（中身を読む）は呼ばない——SFTP のリンクには読む中身が無い。
#[test]
fn symlink_to_directory_resolves_to_linked_directory() {
    let link = "/upload/link";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    fs.mark_as_dir(std::path::PathBuf::from(link));

    let (target, entry, row) = run_symlink_job(fs, link);
    assert_eq!(target, ShortcutTarget::LinkedDirectory);
    assert_eq!(
        entry, None,
        "シンボリックリンクにリンクファイルの解決器を使わない"
    );
    let row = row.expect("フォルダー行と同じ入口へ流すため、行を持ち帰るべき");
    assert_eq!(row.path, std::path::PathBuf::from(link));
    assert_eq!(row.file_type, crate::domain::FileType::Symlink);
}

/// 参照先がファイルなら従来のファイル経路（`File` → 項目自体を FS の能力どおりに開く）。
#[test]
fn symlink_to_file_resolves_to_file_route() {
    let link = "/upload/flink";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::File);
}

/// 参照先が無い（たどった先が `PathNotFound`）ならリンク切れ。
#[test]
fn dangling_symlink_resolves_to_broken_link() {
    let link = "/upload/dangling";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.script_get_item(
        std::path::PathBuf::from(link),
        vec![crate::tests::mocks::file_system_mock::GetItemStep::NotFound],
    );
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::BrokenLink);
}

/// 「無い」以外の失敗は確かめられなかったことを返す。ファイル経路へ落とすと、フォルダーへの
/// リンクに「このファイルを開けない」の通知が出る。
#[test]
fn unreadable_symlink_target_is_reported_not_opened_as_file() {
    let link = "/upload/denied";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_get_item_error(std::path::PathBuf::from(link), "permission denied".into());
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::UnreadableLink);
}

/// リンクをたどらない FS（FTP の `stat` は親の LIST から引くので `Symlink` のまま返る）では
/// 種別を決められないので従来経路（`Unresolved`）へ落とす。フォルダーと決めつけて入らない。
#[test]
fn symlink_on_non_following_filesystem_falls_back() {
    let link = "/pub/link";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    fs.mark_as_symlink(std::path::PathBuf::from(link));
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::Unresolved);
}

/// no-op 通知先が公開されていることの確認（ヘッドレス構成の回帰）。
///
/// **検証はコンパイルそのもの**（型の公開・`dyn` への coerce = オブジェクト安全性）で、
/// no-op の実行結果には観測点が無いため assert は置かない。無検証テストの棚卸し（#894）で
/// 毎回蒸し返さないようにここに理由を残す。
#[test]
fn noop_notifier_is_constructible() {
    let _: Arc<dyn ShortcutResolvedNotifier> = Arc::new(NoopShortcutResolvedNotifier);
}
