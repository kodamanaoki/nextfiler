//! Verification that `ShortcutResolveJob` settles the candidate of a `.url` by **the actual entity of
//! the link target** (#1055 / #1063).
//!
//! `cloud_location_for_url()` looks only at the URL's syntax, so it cannot decide whether a
//! canonical URL is a folder or a file. The job throws `get_item()` at the link target's FS and
//! settles it to a navigation target (`Location`) for a directory, or to one carrying a URI to open
//! externally (`CloudFile`) for a file. If neither can be settled, it falls to `Unresolved` (= the
//! `.url` itself is delegated to the shell = the browser).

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

/// Through which entry point the link file was resolved (#1062).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveEntry {
    /// The route that passes the path as is to the shell API (local).
    Local,
    /// The route via `open_read()` → a temporary file (cloud / archive / remote).
    Remote,
}

/// A substitute `ShortcutResolver` that fixes the resolution result and records which entry point was
/// called.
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

/// A `ShortcutResolvedNotifier` that receives the completion notification.
struct CapturingNotifier(Mutex<mpsc::Sender<ShortcutTarget>>);

impl ShortcutResolvedNotifier for CapturingNotifier {
    fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload) {
        let _ = self.0.lock().unwrap().send(payload.target);
    }
}

/// Passes the candidate returned by `resolver` through the job and returns the settled result that
/// reaches the UI. Passing `sharepoint_fs` as `Some` puts it into the SharePoint slot (= equivalent
/// to being logged in).
fn run_job(
    candidate: ShortcutTarget,
    sharepoint_fs: Option<Arc<MockFileSystem>>,
) -> ShortcutTarget {
    // The `.url` is located locally (has shell capability) = the route that resolves the path directly
    // as before.
    let source_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    run_job_on(candidate, sharepoint_fs, source_fs).0
}

/// Runs the job with `source_fs` (where the link file is located) specified and returns
/// `(settled result, resolution entry point used)`.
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
        .expect("resolution completion should be notified");
    let entry = *resolver.entry.lock().unwrap();
    (target, entry)
}

fn sharepoint(url: &str) -> VirtualPath {
    VirtualPath::SharePoint {
        url: url.to_string(),
    }
}

/// If the link target is confirmed to be a directory, it is passed through as a navigation target.
#[test]
fn confirms_directory_target_against_link_filesystem() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";
    let fs = Arc::new(MockFileSystem::new(vec![url]));
    fs.mark_as_dir(std::path::PathBuf::from(url));

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Location(sharepoint(url)),
        "a candidate confirmed to be a directory should be passed through as a navigation target"
    );
}

/// If the link target is a file, it returns **settled down to the URI to open externally** (#1063).
///
/// A direct link can be obtained for Office-target extensions, so it becomes a desktop Office URI
/// rather than a browser download (the same result as pressing Enter on the same file in a pane).
#[test]
fn resolves_office_file_target_to_desktop_office_uri() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    // No `mark_as_dir` = `get_item()` returns it as a file.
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
        "the link target of an Office-target file should become a desktop Office URI"
    );
}

/// Extensions that are not Office targets are opened with the browser URL (#1063).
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

/// A **file with no extension** is also treated as a file if the actual entity is a file (#1063).
///
/// Previously it was guessed from the extension of the last segment, so a file like `README` was
/// misjudged as a folder and navigated into, producing an enumeration-error toast. The distinction
/// is made by the actual entity, so no extension is needed.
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
        "even without an extension it should be opened as a file if the actual entity is a file"
    );
}

/// When the link target is a file but its URL cannot be obtained, it falls to the existing route
/// (it must not be left unresponsive).
#[test]
fn falls_back_when_file_target_has_no_url() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    // web_openable but no URL registered = both `document_url()` and `browser_url()` fail.
    let fs = Arc::new(MockFileSystem::new(vec![url]).web_openable());

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved
    );
}

/// A file on an FS without the Web URL capability also falls to the existing route.
#[test]
fn falls_back_when_link_filesystem_is_not_web_openable() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/memo.xlsx";
    let fs = Arc::new(MockFileSystem::new(vec![url]));

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), Some(fs)),
        ShortcutTarget::Unresolved
    );
}

/// When the link target cannot be looked up (no such item / API error), it also falls to the
/// existing route. It must not be left unresponsive.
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

/// If the target service's FS has not been put in (= not logged in), it cannot be confirmed, so it
/// falls to the existing route.
#[test]
fn falls_back_when_service_filesystem_is_absent() {
    let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";

    assert_eq!(
        run_job(ShortcutTarget::Location(sharepoint(url)), None),
        ShortcutTarget::Unresolved,
        "when not logged in it cannot be confirmed, so it should fall to the browser"
    );
}

/// A share link cannot be looked up with `get_item()`, so the confirmation is skipped and the
/// decision from the URL's kind marker is used. Querying the FS here would always fail, and folder
/// share links could no longer be opened.
#[test]
fn skips_confirmation_for_sharing_links() {
    let target = sharepoint("https://contoso.sharepoint.com/:f:/s/Team/Ec_AbC123?e=xYz");
    // It must pass even in a situation where no FS is put in = any query would always fail.
    assert_eq!(
        run_job(ShortcutTarget::Location(target.clone()), None),
        ShortcutTarget::Location(target),
        "a share link should skip the confirmation of the actual entity"
    );
}

/// A result derived from a `.lnk` (a local reference target) is outside the confirmation and passes
/// through as is.
#[test]
fn leaves_local_shortcut_results_untouched() {
    let dir = std::path::PathBuf::from("C:\\link_target");
    assert_eq!(
        run_job(ShortcutTarget::Directory(dir.clone()), None),
        ShortcutTarget::Directory(dir)
    );
    assert_eq!(run_job(ShortcutTarget::File, None), ShortcutTarget::File);
}

/// Which entry point is used is decided by **where the link file is located** (#1062).
///
/// The decision is the same `as_shell_actionable()` as the "open" dispatch. Passing a path directly
/// to the shell API on an FS without shell capability (cloud / WebDAV / FTP / SFTP / archive) always
/// fails, and a `.lnk` on a remote would not function as a shortcut.
#[test]
fn chooses_resolve_entry_by_source_filesystem_capability() {
    let local = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, local).1,
        Some(ResolveEntry::Local),
        "an FS that can pass the path to the shell should resolve it as is"
    );

    // Equivalent to cloud (no shell capability, has Web URL capability).
    let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, cloud).1,
        Some(ResolveEntry::Remote),
        "a link file on the cloud should be resolved via a temporary file"
    );

    // Equivalent to an archive (has neither capability).
    let archive = Arc::new(MockFileSystem::new(vec![]));
    assert_eq!(
        run_job_on(ShortcutTarget::Unresolved, None, archive).1,
        Some(ResolveEntry::Remote),
        "a link file inside an archive should also be resolved via a temporary file"
    );
}

/// A result from the remote route (`LocalFile`) is outside the `.url` settling process and passes
/// through as is (#1062).
#[test]
fn leaves_remote_shortcut_file_results_untouched() {
    let target = std::path::PathBuf::from("C:\\link_target\\app.exe");
    let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
    assert_eq!(
        run_job_on(ShortcutTarget::LocalFile(target.clone()), None, cloud).0,
        ShortcutTarget::LocalFile(target)
    );
}

/// Passes a symbolic-link row on SFTP through the resolve job and returns
/// `(settled result, whether the resolver was called, the row that was carried)` (#2879). `fs` is
/// where the link is located (no shell capability).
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
        .expect("resolution completion should be notified");
    let entry = *resolver.entry.lock().unwrap();
    (payload.target, entry, payload.symlink_item)
}

/// A symbolic link has its kind decided by **having the FS where it is located follow it** (#2879).
/// If the referent is a folder, it returns the instruction to enter the link row itself
/// (`LinkedDirectory`) and carries the row back to the UI. The resolver for link files (which reads
/// the contents) is not called — an SFTP link has no contents to read.
#[test]
fn symlink_to_directory_resolves_to_linked_directory() {
    let link = "/upload/link";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    fs.mark_as_dir(std::path::PathBuf::from(link));

    let (target, entry, row) = run_symlink_job(fs, link);
    assert_eq!(target, ShortcutTarget::LinkedDirectory);
    assert_eq!(
        entry, None,
        "the link-file resolver is not used for a symbolic link"
    );
    let row = row.expect("carry the row back so it flows to the same entry as a folder row");
    assert_eq!(row.path, std::path::PathBuf::from(link));
    assert_eq!(row.file_type, crate::domain::FileType::Symlink);
}

/// If the referent is a file, the existing file route (`File` → open the item itself according to the
/// FS's capability).
#[test]
fn symlink_to_file_resolves_to_file_route() {
    let link = "/upload/flink";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::File);
}

/// If there is no referent (the followed target is `PathNotFound`), the link is broken.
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

/// A failure other than "does not exist" returns that it could not be verified. Falling to the file
/// route would show a "cannot open this file" notification for a link to a folder.
#[test]
fn unreadable_symlink_target_is_reported_not_opened_as_file() {
    let link = "/upload/denied";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_get_item_error(std::path::PathBuf::from(link), "permission denied".into());
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::UnreadableLink);
}

/// On an FS that does not follow links (FTP's `stat` is derived from the parent's LIST, so it comes
/// back as `Symlink`), the kind cannot be decided, so it falls to the existing route
/// (`Unresolved`). It does not assume a folder and enter it.
#[test]
fn symlink_on_non_following_filesystem_falls_back() {
    let link = "/pub/link";
    let fs = Arc::new(MockFileSystem::new(vec![link]));
    fs.mark_as_symlink(std::path::PathBuf::from(link));
    assert_eq!(run_symlink_job(fs, link).0, ShortcutTarget::Unresolved);
}

/// Confirms that the no-op notification target is public (a regression guard for the headless
/// configuration).
///
/// **The verification is compilation itself** (the type being public, and coercion to `dyn` = object
/// safety); there is no observation point in the no-op's execution result, so no assert is placed.
/// The reason is left here so that it is not raised again every time in the audit of untested tests
/// (#894).
#[test]
fn noop_notifier_is_constructible() {
    let _: Arc<dyn ShortcutResolvedNotifier> = Arc::new(NoopShortcutResolvedNotifier);
}
