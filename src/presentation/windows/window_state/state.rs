use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::auth_services::AuthServices;
use crate::application::history_manager::HistoryManager;
use crate::application::job_manager::{
    FileOperationNotifier, JobId, JobManager, ListDirectoryNotifier, PreviewReadyNotifier,
    RoleResolvedNotifier, SortDoneNotifier, TreeExpansionNotifier,
};
use crate::application::navigator::CloudFileSystems;
use crate::application::preview::PreviewResolver;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::application::roles_updater::RoleResolver;
use crate::application::roles_updater::ViewportRolesUpdater;
use crate::application::tab_decoration_manager::TabDecorationManager;
use crate::application::transfer_rate::TransferRateEstimator;
use crate::domain::FileSystem;
use crate::domain::config::{ConfigStore, ViewProperties};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Pending state of one running `ApplyViewPropsJob` (#485): the collection buffer of descendant
/// URLs shared with the scan worker, and the view-settings snapshot to apply. The completion
/// notification looks this pair up and applies it to the config.
pub type ApplyViewPropsPending = (Arc<Mutex<Vec<String>>>, ViewProperties);

/// Report-pending state of one move of a clipboard paste (#873).
///
/// `top_level` is the **number of top-level items** at submission. It is matched against the
/// completion notification's `TransferUndoInfo.items` (the top-level items whose destination was
/// actually created), and the completion is reported only when all of them are there. The job
/// result can be `Ok` even when conflicts were skipped or a directory was partially copied, so
/// `result.is_ok()` alone does not mean "everything was moved".
pub struct PendingPasteMove {
    /// The clipboard data object it was taken from (where the report is written back).
    pub data: windows::Win32::System::Com::IDataObject,
    /// The number of top-level items at submission.
    pub top_level: usize,
    /// The top-level items at submission (the `CF_HDROP` paths). Together with the completion
    /// report, they are used to delete the cut generation of the same set from the clipboard
    /// history (#1433).
    pub paths: Vec<std::path::PathBuf>,
}

/// Material for one move (#1412) that is submitted after a new-folder creation.
///
/// Creation is a job, so the destination exists only after the completion notification arrives.
/// **The item list is carried exactly as it was resolved at submission** — re-reading the
/// selection at completion could be moved by the re-listing that runs in between
/// (`refresh_ui_after_op`), and it would also no longer be what the Issue calls "the items that
/// were selected when the command was invoked".
///
/// Conversely, **the destination is not held here**. The location that gets created is unknown at
/// submission (the convention of
/// [`WritableFileSystem::create_dir`](crate::domain::file_system::WritableFileSystem::create_dir):
/// the normalized path for local, the new id for id-based clouds), so it is assembled with
/// [`VirtualPath::child_for_listing_item`] from the real path the completion notification carries
/// and `parent` / `name`.
///
/// [`VirtualPath::child_for_listing_item`]: crate::domain::virtual_path::VirtualPath::child_for_listing_item
pub struct PendingMoveIntoNewDir {
    /// The items to move (each item carries its source FS; #1644).
    pub sources: Vec<crate::domain::file_system::TransferSource>,
    /// The location of the creation folder (= the parent of the new folder).
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// The folder name that was entered. Used as the display name of the destination location.
    pub name: String,
    /// The destination FS (= the FS of the creation folder).
    pub dest_fs: Arc<dyn crate::domain::FileSystem>,
    /// The restore destination for Undoing the move (FS boundary form). `None` if it cannot be
    /// determined uniquely.
    pub undo_src_dir: Option<std::path::PathBuf>,
    /// The table of source keys (fixed before they are lowered to the boundary form; #2069).
    pub tag_keys: crate::application::tag_follow::TagSourceKeys,
}

/// Material for one entry (#1483) that is performed after a new-folder creation.
///
/// It holds no destination for the same reason as [`PendingMoveIntoNewDir`] — the location that
/// gets created is unknown at submission, so it is assembled with
/// [`VirtualPath::child_for_listing_item`] from the real path the completion notification carries
/// and `parent` / `name`.
///
/// It notes **which pane to move and where that pane was at the time**. Creation is a job, so
/// until it completes the user can move to another folder or switch tabs. It enters only if the
/// pane's active tab is still at the noted location (this keeps a tab that never saw a `K` press
/// from jumping to another folder a few seconds later). What it checks is **the location, not the
/// identity of the tab**, so if the user switched to another tab that opens the same location,
/// that tab is the one that enters.
pub struct PendingEnterCreatedDir {
    /// The pane to enter (the pane that submitted the creation).
    pub pane_index: usize,
    /// The location of the creation folder (= the parent of the new folder).
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// The folder name that was entered. Used as the display name of the entry-target location.
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    ListView,
    TreeView,
}

impl FocusedPane {
    /// The scope of the binding table (#1351). Used to look up a focus-independent command from an
    /// input field by the bindings of the pane it returns to ([`focus_independent_command_for`]).
    ///
    /// [`focus_independent_command_for`]: crate::presentation::keyboard::binding::focus_independent_command_for
    pub fn binding_scope(self) -> crate::presentation::keyboard::binding::Scope {
        match self {
            Self::ListView => crate::presentation::keyboard::binding::Scope::List,
            Self::TreeView => crate::presentation::keyboard::binding::Scope::Tree,
        }
    }
}

/// The background-job notification targets of one window (#798). Each of the 12 trait objects holds
/// the same `FileOperationWindowsNotifier`, which holds **that window's HWND**, under a different
/// face. Each window has its own entity, so the completion notification of a job of window A
/// structurally cannot reach window B.
pub struct WindowNotifiers {
    pub file_operation: Arc<dyn FileOperationNotifier>,
    pub list_directory: Arc<dyn ListDirectoryNotifier>,
    pub tree_expansion: Arc<dyn TreeExpansionNotifier>,
    pub role_resolved: Arc<dyn RoleResolvedNotifier>,
    pub sort_done: Arc<dyn SortDoneNotifier>,
    pub preview_ready: Arc<dyn PreviewReadyNotifier>,
    pub shortcut_resolved: Arc<dyn crate::application::job_manager::ShortcutResolvedNotifier>,
    pub duplicate_name_resolved:
        Arc<dyn crate::application::job_manager::DuplicateNameResolvedNotifier>,
    pub folder_size: Arc<dyn crate::application::job_manager::FolderSizeNotifier>,
    pub metadata_scan: Arc<dyn crate::application::job_manager::MetadataScanNotifier>,
    pub info_metadata: Arc<dyn crate::application::job_manager::InfoMetadataNotifier>,
    pub info_links: Arc<dyn crate::application::job_manager::InfoLinksNotifier>,
}

impl WindowNotifiers {
    /// Builds the 12 faces from one notification target that implements all the traits (the
    /// product's `FileOperationWindowsNotifier` has this form).
    pub fn from_one<T>(notifier: Arc<T>) -> Self
    where
        T: FileOperationNotifier
            + ListDirectoryNotifier
            + TreeExpansionNotifier
            + RoleResolvedNotifier
            + SortDoneNotifier
            + PreviewReadyNotifier
            + crate::application::job_manager::ShortcutResolvedNotifier
            + crate::application::job_manager::DuplicateNameResolvedNotifier
            + crate::application::job_manager::FolderSizeNotifier
            + crate::application::job_manager::MetadataScanNotifier
            + crate::application::job_manager::InfoMetadataNotifier
            + crate::application::job_manager::InfoLinksNotifier
            + 'static,
    {
        Self {
            file_operation: notifier.clone(),
            list_directory: notifier.clone(),
            tree_expansion: notifier.clone(),
            role_resolved: notifier.clone(),
            sort_done: notifier.clone(),
            preview_ready: notifier.clone(),
            shortcut_resolved: notifier.clone(),
            duplicate_name_resolved: notifier.clone(),
            folder_size: notifier.clone(),
            metadata_scan: notifier.clone(),
            info_metadata: notifier.clone(),
            info_links: notifier,
        }
    }
}

pub struct WindowServices {
    /// The process-wide shared services (#798). They are handed out from here when a new window is
    /// built. The individual fields below (`cloud_fs` etc.) are clones of the `Arc`s inside it,
    /// kept so that the callers' `state.services.xxx` need not change.
    /// `None` occurs only in tests that build `WindowServices` directly (the product is always
    /// `Some`).
    pub shared: Option<Arc<crate::presentation::windows::shared_services::SharedServices>>,
    pub job_manager: Option<JobManager>,
    /// The registry that looks up the `AuthService` of every service by `ServiceType` (formerly 6
    /// `Option<Arc<AuthService>>` fields). It is immutable once built at startup, and shares the
    /// same `Arc<AuthServices>` as the routers of all panes/tabs. SharePoint and OneDriveBusiness
    /// register the same instance under 2 keys.
    pub auth_services: Arc<AuthServices>,
    pub history_manager: Arc<HistoryManager>,
    pub registered_folder_manager: Arc<RegisteredFolderManager>,
    /// Tab coloring and custom names (#1437). Held per path (`VirtualPath::to_canonical_url()`).
    pub tab_decoration_manager: Arc<TabDecorationManager>,
    pub config_repository: Option<Arc<dyn ConfigStore>>,
    /// The persistence target of tags (#1317; `tags.toml`). Saved on every attach/detach and every
    /// change of a tag definition. `None` means the tag feature is not wired (tests etc.).
    pub tag_repository: Option<Arc<crate::infrastructure::tag_repository::TagRepository>>,
    /// The persistence target of tab sets (#1396; `tab_sets.toml`). It has no cache and is read on
    /// every operation. `None` means it is not wired (tests etc.).
    pub tab_set_repository:
        Option<Arc<crate::infrastructure::tab_set_repository::TabSetRepository>>,
    /// The persistent cache of folder sizes (#1415). An in-memory table shared by all windows and
    /// all jobs. `None` means it is not wired (tests etc.).
    pub folder_size_cache: Option<Arc<crate::application::folder_size_cache::FolderSizeCache>>,
    /// The persistence target of the folder-size cache (`folder_sizes.toml`). `None` means it is
    /// not wired (tests etc.).
    pub folder_size_cache_repository:
        Option<Arc<crate::infrastructure::folder_size_cache_repository::FolderSizeCacheRepository>>,
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    /// The cloud FS store shared with the routers of all panes/tabs. Filled in/discarded on
    /// sign-in/sign-out, and the tree view etc. also refer to it (it merges the former `*_fs`
    /// fields).
    pub cloud_fs: Arc<CloudFileSystems>,
    /// The SFTP connection store (sftp://) shared with the routers of all panes/tabs. It has a
    /// dedicated runtime, known_hosts and a connection cache, shared by the connection dialog's
    /// establishment and scheme resolution.
    pub sftp_connections: Arc<SftpConnections>,
    /// The FTP/FTPS connection store (ftp:// / ftps://) shared with the routers of all panes/tabs.
    /// It has a certificate TOFU store and a connection cache, shared by the connection dialog's
    /// establishment and scheme resolution.
    pub ftp_connections: Arc<FtpConnections>,
    /// The WebDAV connection store (webdav:// / davs://) shared with the routers of all
    /// panes/tabs. It has a certificate TOFU store and a connection cache, shared by the
    /// connection dialog's establishment and scheme resolution.
    pub webdav_connections: Arc<WebDavConnections>,
    pub s3_connections: Arc<S3Connections>,
    pub seafile_connections: Arc<SeafileConnections>,
    pub mega_connections: Arc<MegaConnections>,
    pub wpd_devices: Arc<WpdDevices>,
    pub file_operation_notifier: Arc<dyn FileOperationNotifier>,
    /// The notification target dedicated to list-view directory listing jobs. Holds the same
    /// `FileOperationWindowsNotifier` instance as `file_operation_notifier` as a separate trait
    /// object.
    pub list_directory_notifier: Arc<dyn ListDirectoryNotifier>,
    /// The notification target dedicated to tree-view child-expansion jobs. Holds the same
    /// `FileOperationWindowsNotifier` instance as `file_operation_notifier` as a separate trait
    /// object.
    pub tree_expansion_notifier: Arc<dyn TreeExpansionNotifier>,
    /// The notification target dedicated to visible-range role resolution jobs. Holds the same
    /// `FileOperationWindowsNotifier` instance as `file_operation_notifier` as a separate trait
    /// object.
    pub role_resolved_notifier: Arc<dyn RoleResolvedNotifier>,
    /// The notification target dedicated to the background job that re-sorts by a column header
    /// (#540 Phase 2b route B). Holds the same `FileOperationWindowsNotifier` instance as
    /// `file_operation_notifier` as a separate trait object.
    pub sort_done_notifier: Arc<dyn SortDoneNotifier>,
    /// The notification target dedicated to preview generation jobs (#795). Holds the same
    /// `FileOperationWindowsNotifier` instance as `file_operation_notifier` as a separate trait
    /// object.
    pub preview_ready_notifier: Arc<dyn PreviewReadyNotifier>,
    /// The result notification target of `ShortcutResolveJob` (#1054). Carried to the UI thread by
    /// `WM_APP`.
    pub shortcut_resolved_notifier:
        Arc<dyn crate::application::job_manager::ShortcutResolvedNotifier>,
    /// The result notification target of `DuplicateNameResolveJob` (#1087). Carried to the UI
    /// thread by `WM_APP`.
    pub duplicate_name_resolved_notifier:
        Arc<dyn crate::application::job_manager::DuplicateNameResolvedNotifier>,
    /// The notification target of the progress and results of `FolderSizeJob` (#39). Carried to
    /// the UI thread by `WM_APP`.
    pub folder_size_notifier: Arc<dyn crate::application::job_manager::FolderSizeNotifier>,
    /// The completion notification target of the full metadata scan (`MetadataScanJob`, #1385).
    /// Carried to the UI thread by `WM_APP`. Unlike the other jobs, it is not passed when the
    /// `JobManager` is built; it is passed to `JobManager::request_metadata_scan` on every
    /// submission.
    pub metadata_scan_notifier: Arc<dyn crate::application::job_manager::MetadataScanNotifier>,
    /// The completion notification target of the Details tab's metadata reading
    /// (`InfoMetadataJob`, #1507). Carried to the UI thread by `WM_APP`. Like
    /// `metadata_scan_notifier`, it is passed to `request_info_metadata` on every submission.
    pub info_metadata_notifier: Arc<dyn crate::application::job_manager::InfoMetadataNotifier>,
    /// The notification target of the Details tab's link information (`InfoLinksJob`, #3373).
    /// Passed on every submission, as `info_metadata_notifier` is.
    pub info_links_notifier: Arc<dyn crate::application::job_manager::InfoLinksNotifier>,
    /// The reader behind `InfoLinksJob` (#3373).
    pub link_info_reader: Arc<dyn crate::domain::link::LinkInfoReader>,
    /// The backend of visible-range role resolution (by default `SHGetFileInfoW`-based). Called
    /// from `RolesUpdater` via `JobManager::request_role_resolve`.
    pub role_resolver: Arc<dyn RoleResolver>,
    /// The thumbnail resolution backend (`IShellItemImageFactory::GetImage`). When
    /// `RoleKind::Thumbnail` is submitted, the submitter (`RolesController::submit_role_jobs`)
    /// selects it by kind (#534).
    pub thumbnail_resolver: Arc<dyn RoleResolver>,
    /// The backend that resolves the cloud sync state (the shell property
    /// `System.StorageProviderState`). When `RoleKind::SyncStatus` is submitted, the submitter
    /// (`RolesController::submit_role_jobs`) selects it by kind (#1105).
    pub sync_status_resolver: Arc<dyn RoleResolver>,
    /// The backend that resolves the `Zone.Identifier` zone. When `RoleKind::ZoneId` is submitted,
    /// the submitter (`RolesController::submit_role_jobs`) selects it by kind (#1373).
    pub zone_id_resolver: Arc<dyn RoleResolver>,
    /// The backend that resolves item metadata (EXIF, ID3, document information; #1385). When
    /// `RoleKind::Metadata` is submitted, the submitter (`RolesController::submit_role_jobs`)
    /// selects it by kind.
    pub metadata_resolver: Arc<dyn RoleResolver>,
    /// The set of providers of the item-state overlay (#479). `OverlayController` calls `scan`
    /// from a background thread on every completed navigation. If no provider is registered, the
    /// scan itself is not started.
    pub overlay_providers: Arc<crate::application::overlay_provider::OverlayProviderRegistry>,
    /// The preview resolution backend (WIC image decoding + text reading). `PreviewController`
    /// uses it via `JobManager::request_preview` (#795).
    pub preview_resolver: Arc<dyn PreviewResolver>,
    /// The backend that resolves the target of a shortcut (`.lnk`) (`IShellLinkW`).
    /// `FileExecuteController` uses it via `JobManager::request_resolve_shortcut` (#1054). It is
    /// not called on the UI thread.
    pub shortcut_resolver: Arc<dyn crate::domain::shortcut::ShortcutResolver>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    /// The decision point of archive file-name encoding (#1502).
    ///
    /// **The same `Arc`** as the one handed to the browsing side (`ZipArchiveProvider`) and the
    /// extraction side (`LocalFileSystem`). When `ArchiveEncodingController` writes a per-archive
    /// override here, the next listing and the next extraction both run with the new code page.
    pub archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    /// The custodian of the passwords of encrypted archives (#1397).
    ///
    /// Like `archive_encoding`, **the same `Arc`** as the one handed to the browsing side
    /// (provider) and the extraction side (`ExtractJob`). A key entered once for extraction also
    /// works for the listing and the preview.
    pub archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    pub dialog_service: Arc<dyn DialogService>,
    pub view_factory: Arc<dyn crate::presentation::components::view_factory::ViewFactory>,
    /// The publishing target of the taskbar jump list (#799). Called from
    /// `JumpListController::refresh`.
    pub jump_list_publisher: Arc<dyn crate::domain::jump_list::JumpListPublisher>,
    /// What was most recently published to the jump list (#799).
    ///
    /// The trigger for an update comes on every navigation, but unless the head of the history
    /// changes, the content to list does not change either. By matching against this and
    /// publishing **only when the content changed**, the round trips to the shell drop to the
    /// number of real changes (the "rate limiting" the Issue speaks of is achieved by a diff
    /// instead of a timer). `None` if nothing has been published.
    pub published_jump_list: Option<Vec<crate::domain::jump_list::JumpListCategory>>,
    /// Whether to list "Recent" in the jump list (#799, config `[jump_list] recent_enabled`).
    ///
    /// Read from the config at startup, and followed through the settings-change notification
    /// (`on_settings_changed`). A cache so that the config is not re-read on every navigation.
    pub jump_list_recent_enabled: bool,
}

/// The progress dialog of one job and its accompanying state (#2021).
pub struct ProgressDialogEntry {
    pub dialog: Box<dyn ProgressDialog>,
    /// Whether `reveal()` (ShowWindow) has been done. Raised only once, at the first real
    /// progress (processed_items > 0 or total_bytes > 0).
    pub shown: bool,
    /// The estimator of transfer speed and remaining time (#904). It has the same lifetime as the
    /// dialog and is independent per job (inheriting the accumulation of another job would show a
    /// speed higher than the real one).
    pub rate: TransferRateEstimator,
    /// The cascade display tier (the `slot` of `DialogService::create_progress_dialog`).
    pub slot: usize,
    /// Whether it entered the post-copy verification stage (#1387). The basis of the operation
    /// label's "(verifying)", referred to every time the label is rebuilt (every time the number
    /// of queued jobs changes).
    pub verifying: bool,
}

pub struct UIState {
    pub pane_manager: PaneManager,
    pub tree_view_state: TreeViewState,
    pub layout_state: LayoutState,
    pub ui_components: UIComponents,
    pub theme_state: ThemeState,
    pub search_state: SearchState,
    /// Whether it received the first stroke of a two-stroke chord and is waiting for the second
    /// (#1351). The writer is [`KeyPrefixController`](super::KeyPrefixController). It lives in a
    /// [`Cell`](std::cell::Cell) so that the clearing side, which holds only `&WindowState` (the
    /// key filter, `WM_ACTIVATE`), can write it too.
    pub pending_prefix: std::cell::Cell<Option<super::PendingPrefix>>,

    /// The migemo dictionary (#864). Matches incremental search against Japanese file names by
    /// romaji. The dictionary is not bundled; the one pointed to in the settings is read **on a
    /// background thread**, and until the read finishes / if there is no setting, it works with
    /// the conventional ASCII prefix match. For details see [`migemo_state`](super::migemo_state).
    pub migemo: super::migemo_state::MigemoState,

    /// The free space of the drive that holds the current path of the active pane (#680 / #1192).
    /// `GetDiskFreeSpaceExW` can be slow (5.8 seconds measured on a cold network drive), so it is
    /// queried **on a background thread** at the milestones that pass through
    /// [`StatusUiController::update_status_bar`], such as navigation and the completion of a file
    /// operation, and the result is received later. For details see [`disk_space`].
    ///
    /// [`StatusUiController::update_status_bar`]: super::StatusUiController::update_status_bar
    /// [`disk_space`]: super::disk_space
    pub disk_space: super::disk_space::DiskSpaceState,

    /// The number of the latest drive-cycle request (`Ctrl+←` / `Ctrl+→`, #3046). The readiness of
    /// the candidate drives is asked on a worker thread, and a result whose number is not this one
    /// (a newer press superseded it) is dropped. See
    /// [`NavigationController::cycle_drive`](super::NavigationController::cycle_drive).
    pub drive_cycle_seq: u64,

    /// The drive-cycle request whose answer has not arrived yet (#3046), a copy of what the worker
    /// was given. Cleared when the answer for it is applied or dropped. Tests resolve it in place
    /// of the worker (`NavigationController::run_pending_drive_cycle`).
    pub(crate) drive_cycle_pending: Option<super::navigation_controller::DriveCycleRequest>,

    /// Holds the loading state of the home screen (#681) per pane number. Collecting the contents
    /// includes drive enumeration, resolving the `.lnk` files of Recent and getting capacity, so
    /// it runs on a **background thread**, narrowed to one at a time per pane. For details see
    /// [`home_controller`](super::home_controller).
    pub home_load: std::collections::HashMap<usize, super::home_controller::HomeLoadState>,

    /// The progress state (#1198) of the existence check (#552) of the displayed folder. The
    /// check is run **on a background thread** from a timer with a 1-second period, and the
    /// result is received later. For details see [`folder_existence`].
    ///
    /// [`folder_existence`]: super::folder_existence
    pub folder_existence: super::folder_existence::FolderExistenceState,

    /// The progress state (#1206) of the per-item stat (#548/#549) needed to apply watch events as
    /// a diff. Events carry only the base name, so building the diff needs `get_item`, but that
    /// blocks for ten-odd seconds on a network drive, so it is taken **on a background thread**
    /// and the result is received later. For details see [`fs_event_stat`].
    ///
    /// [`fs_event_stat`]: super::fs_event_stat
    pub fs_event_stat: super::fs_event_stat::FsEventStatState,

    /// Watching of WPD devices being plugged and unplugged (#2758). The previous enumeration and
    /// the notification registration. For details see
    /// [`wpd_device_controller`](super::wpd_device_controller).
    pub wpd_device_watch: super::wpd_device_controller::WpdDeviceWatch,

    /// The handle of the main window (fixed in `WM_CREATE`). The destination to which background
    /// threads post `AppMessage`. `None` in a `WindowState` that is created before the window is.
    pub main_window: Option<windows::Win32::Foundation::HWND>,

    // File Operation Status
    /// The material for the status bar's "Processing... (N)". `CompletionRoute` counts the jobs
    /// that are `Generic` / `GenericNoRefresh`, **without distinguishing lane or state** (+1 on
    /// submission, -1 on completion; the increment happens in one place only,
    /// `record_job_submission`).
    ///
    /// The progress dialog's "(N remaining)" **does not use this** (#2022). That is the number of
    /// jobs queued on the Exclusive lane, taken from `JobManager::list_jobs()`. Using one count
    /// with two meanings would mix even a verification started during a copy (running concurrently
    /// on the Concurrent lane) into the "remaining".
    pub processing_tasks_count: usize,
    /// The progress dialogs being shown (one per job; #2021).
    ///
    /// It used to be fixed at one, and discarded the progress of any `JobId` other than the one
    /// being shown. Jobs on the Concurrent lane (verification, duplicate search, the scan of a
    /// sync, applying view settings to a subtree) run at the same time as an Exclusive copy and
    /// each shows a progress dialog, so the progress of the later arrival was not visible at all.
    /// The completion notification takes out only its own dialog from here by `JobId` and closes
    /// it.
    pub progress_dialogs: HashMap<JobId, ProgressDialogEntry>,
    /// The operation label set just before the `with_job_manager` call (a temporary value that is
    /// transferred to `pending_op_labels` on submission). It has two parts: the "verb"
    /// (`progress-operation-copy` etc.) and the "summary of the target" (see [`OpLabel`]).
    pub current_op_label: Option<super::op_label::OpLabel>,
    /// The operation label of each submitted job. Referred to when the dialog is created (only the
    /// verb is used).
    pub pending_op_labels: HashMap<JobId, super::op_label::OpLabel>,
    /// The history of jobs completed in this session (#2020). The completion notification
    /// (`handle_file_op_complete`) pushes them one at a time. A ring buffer kept apart so that the
    /// completed state is **not returned to the registry** (#450), of the same form as the
    /// notification history (`ToastManager::history`). Not persisted.
    pub job_history: crate::presentation::components::job_history::JobHistory,
    /// For each running `ApplyViewPropsJob` (#485), the collection target (the buffer of
    /// descendant URLs shared with the scan worker) and the view-settings snapshot to apply. The
    /// completion notification (`op_type=APPLY_VIEW_PROPS`) looks this entry up and applies and
    /// saves it to the config in one go on the UI thread (to keep config writes on the UI thread
    /// alone, the scan job itself does not touch the config).
    pub pending_apply_view_props: HashMap<JobId, ApplyViewPropsPending>,
    /// For each running `UnblockJob` (#1373), the number of `Zone.Identifier` marks actually
    /// removed (a counter shared with the job). The completion notification
    /// (`op_type=UNBLOCK_ITEMS`) looks this entry up and reports the number in a toast. The number
    /// does not ride on the completion notification, so it is noted here at submission (the same
    /// form as `collected` of `pending_apply_view_props`).
    pub pending_unblock: HashMap<JobId, Arc<std::sync::atomic::AtomicUsize>>,
    /// For each running scan job of a folder sync (#940), the collection target and the identity
    /// of the left and right sides. The completion notification (`op_type=SYNC_SCAN`) looks this
    /// entry up and connects to the preview → execution job submission. So that it syncs to the
    /// target at submission even if the panes move during the scan, the paths and FS are held
    /// here.
    pub pending_folder_sync:
        HashMap<JobId, crate::presentation::windows::window_state::PendingSync>,
    /// For each running calculation job of file verification (#643), the collection target. The
    /// completion notification (`op_type = HASH_FILES`) looks this entry up and shows the result
    /// dialog.
    pub pending_file_verify:
        HashMap<JobId, crate::presentation::windows::window_state::PendingVerify>,
    /// For each running checksum-file creation job (#1391), the receiver of the result. The
    /// completion notification (`op_type = CREATE_CHECKSUM`) looks this entry up and shows the
    /// number created in a toast.
    pub pending_create_checksum:
        HashMap<JobId, crate::presentation::windows::window_state::PendingCreateChecksum>,
    /// For each running job that verifies with a checksum file (#1391), the receiver of the
    /// result. The completion notification (`op_type = VERIFY_CHECKSUMS`) looks this entry up and
    /// shows the result dialog.
    pub pending_verify_checksum:
        HashMap<JobId, crate::presentation::windows::window_state::PendingVerifyChecksum>,
    /// For each running text detection job (#1369), the receiver of the result. The completion
    /// notification (`op_type = ANALYZE_TEXT`) looks this entry up and shows the conversion
    /// dialog.
    pub pending_analyze_text:
        HashMap<JobId, crate::presentation::windows::window_state::PendingAnalyzeText>,
    /// For each running text conversion job (#1369), the receiver of the result. The completion
    /// notification (`op_type = CONVERT_TEXT`) looks this entry up and shows the number converted
    /// in a toast.
    pub pending_convert_text:
        HashMap<JobId, crate::presentation::windows::window_state::PendingConvertText>,
    /// For each running image rotation job (#2016), the receiver of the result. The completion
    /// notification (`op_type = ROTATE_IMAGES`) looks this entry up and shows a toast with the
    /// number and the re-encoding confirmation.
    pub pending_rotate_images:
        HashMap<JobId, crate::presentation::windows::window_state::PendingRotateImages>,
    /// For each running copy / move job (#1904), the item list that was submitted and the
    /// destination. When the completion notification brings items that were not carried, this
    /// entry is looked up to show a list dialog and resubmit the selected ones. **The completion
    /// notification does not carry "where the transfer was headed"**, so the material for
    /// resubmission can be taken only at submission (the same form as `pending_folder_sync`).
    pub pending_transfer_report:
        HashMap<JobId, crate::presentation::windows::window_state::PendingTransferReport>,
    /// The progress of the prompt that asks for the key of an encrypted archive (#1961). **It asks
    /// only once about the same archive**; requests for the same archive that arrive while it is
    /// open are queued here and handled together once the answer is in. When both panes of a dual
    /// pane open the same archive, the failures arrive independently per pane, and moreover 2 of
    /// them get queued at the same time (the modal loop of the first dispatches the second on the
    /// spot), so looking only at the custodian would make the user enter the same key twice. For
    /// details see [`ArchivePromptState`](super::directory_listing_controller::ArchivePromptState).
    pub archive_prompt: super::directory_listing_controller::ArchivePromptState,
    /// The folder size calculation in progress / just finished (#39). Only one runs at a time, and
    /// pressing again or moving discards the previous calculation. The status bar reads this to
    /// show "calculating" and the result separately.
    pub folder_size: Option<crate::presentation::windows::window_state::FolderSizeState>,
    /// For each running scan job of duplicate file search (#879), the collection target and the
    /// origin. The completion notification (`op_type = FIND_DUPLICATES`) looks this entry up and
    /// shows the result dialog. So that the target at submission can be deleted even if the panes
    /// move during the scan, the origin and FS are held here (for the same reason as
    /// `PendingSync` — re-reading from the pane at completion would go to delete on a different
    /// FS).
    pub pending_duplicate_scan:
        HashMap<JobId, crate::presentation::windows::window_state::PendingDuplicateScan>,
    /// For each writing job of a list export (#1366), the receiver of the result and the write
    /// destination. The completion notification (`op_type = EXPORT_LIST`) looks this entry up and
    /// shows the number in a toast.
    pub pending_export_list:
        HashMap<JobId, crate::presentation::windows::window_state::PendingExportList>,
    /// For each running bulk folder creation (#1365), the receiver of the result. The completion
    /// notification (`op_type = CREATE_DIRS`) looks this entry up and shows the number created,
    /// the number skipped and the failures in a toast.
    pub pending_create_dirs: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CreateDirsOutcome>>,
    >,
    /// For each running bulk file creation (#2678), the receiver of the result. The completion
    /// notification (`op_type = CREATE_FILES_FROM_TEMPLATE`) looks this entry up and shows the
    /// number created and the failures in a toast.
    pub pending_create_files: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CreateFilesOutcome>>,
    >,
    /// For each running copy of a folder structure (#1365), the receiver of the result. The
    /// completion notification (`op_type = COPY_DIR_TREE`) looks this entry up and puts the lines
    /// on the clipboard.
    pub pending_copy_dir_tree: HashMap<
        JobId,
        std::sync::Arc<std::sync::Mutex<crate::application::job_manager::CopyDirTreeOutcome>>,
    >,
    /// For each running content comparison job of folder comparison (#1349), the index, the
    /// condition and the list at submission. The completion notification
    /// (`op_type = COMPARE_CONTENT`) looks this entry up, records the groups that matched and
    /// marks them.
    pub pending_compare_mark:
        HashMap<JobId, crate::presentation::windows::window_state::PendingCompareMark>,
    /// For each running fetch job for the diff tool (#1382), the material needed to launch and the
    /// temporary directory. The completion notification (`op_type = FETCH_FOR_DIFF`) looks this
    /// entry up and launches the diff tool on success, or deletes the temporary directory
    /// otherwise.
    pub pending_diff_fetch:
        HashMap<JobId, crate::presentation::windows::window_state::PendingDiffFetch>,
    /// The sessions of editing a remote file (#1458) and the notes of the fetch / write-back jobs.
    /// They go down together when the window closes, and the `Drop` of each session stops the
    /// watching and cleans up the temporary copy.
    pub remote_edits: crate::presentation::windows::window_state::RemoteEditState,
    /// The notes of the fetch jobs for opening (#2880) a file on an FS that can be opened neither
    /// by the shell nor by a browser. The completion notification (`op_type = FETCH_FOR_OPEN`)
    /// looks this entry up and opens the fetched copy by its association on success, or deletes
    /// the temporary directory otherwise.
    pub remote_opens: crate::presentation::windows::window_state::RemoteOpenState,
    /// The property sheets waiting for their posted delivery (#3170). The post carries only the
    /// id, so a request still queued when the window is destroyed goes with this state.
    pub queued_properties: crate::presentation::windows::window_state::QueuedProperties,
    /// For each running pre-confirmation scan job of a conditional deletion (#2240), the
    /// collection target and the registered name / condition. The completion notification
    /// (`op_type = COLLECT_FILTERED_DELETE`) looks this entry up and shows the confirmation
    /// dialog.
    pub pending_filtered_delete:
        HashMap<JobId, crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete>,
    /// For each **move job** submitted by a paste from the clipboard (#873), the report-pending
    /// information. Held so that `CFSTR_PERFORMEDDROPEFFECT` is written back only after the
    /// completion notification confirms that "all top-level items were actually moved". If it
    /// were reported at submission, then even if the transfer later failed, was canceled or was
    /// partially skipped, the cut-source app would still be told "move complete".
    pub pending_paste_move: HashMap<JobId, PendingPasteMove>,
    /// The temporary directory used by a paste (#874) of a virtual file
    /// (`CFSTR_FILEDESCRIPTORW`) from another app. Materialization → transfer is a two-step
    /// process, so it is deleted after waiting for the transfer job to complete (whether by
    /// success, failure or cancellation).
    pub pending_paste_temp: HashMap<JobId, std::path::PathBuf>,
    /// For each creation job, the move that continues it when "Move the selected items into it"
    /// was chosen at new-folder creation (#1412). Looked up and submitted at the
    /// completion notification **only if the creation succeeded**. The entry is removed in every
    /// outcome.
    pub pending_move_into_new_dir: HashMap<JobId, PendingMoveIntoNewDir>,
    /// For each creation job, the entry that continues it when "Open the new folder after creating
    /// it" was chosen at new-folder creation (#1483). Looked up and navigated at the completion
    /// notification **only if the creation succeeded**. The entry is removed in every outcome.
    pub pending_enter_created_dir: HashMap<JobId, PendingEnterCreatedDir>,
    /// The sequence of built-in commands being run (#1536). Only one sequence runs at a time per
    /// window, and it is `None` when none is running. How it advances is described in
    /// [`CommandSequenceController`](crate::presentation::windows::window_state::CommandSequenceController).
    pub command_sequence: Option<crate::presentation::windows::window_state::CommandSequence>,

    /// The handle saved when each pane (ListView/TreeView) gained focus. Used to return with the
    /// Tab key etc.
    pub last_focused_hwnd: Option<windows::Win32::Foundation::HWND>,

    /// The toast notification manager. Initialized after the main window is created.
    pub toast_manager: Option<crate::presentation::components::toast_notification::ToastManager>,

    /// Central management of visible-range role resolution. One instance shared by the LV/TV,
    /// which does `set_items` / `update_viewport` / `pause` / `resume` per ViewId.
    pub roles_updater: ViewportRolesUpdater,

    /// The info-tip thumbnail generation being submitted (#1435). One per window, and each
    /// request cancels the previous job (only one tip is shown at a time). The completion
    /// notification is dispatched by this job ID and does not touch the resolution state of
    /// `roles_updater`.
    pub tip_thumb_job: Option<crate::presentation::windows::window_state::roles_controller::TipThumbJob>,

    /// The sidebar Panels (Issue #483). `PanelHost` notifies them all at once of a change of the
    /// active URL. Unifies the elements that "follow the active URL", such as the address bar and
    /// the tree view, onto a common base.
    pub panels: Vec<Box<dyn crate::presentation::panels::Panel>>,

    /// The local folder watch of each pane (#536). Looked up by `pane_index` and attached to the
    /// displayed `Physical` folder. Re-attached when the watch target changes through navigation
    /// or a tab switch, and `None` when a non-local location is displayed. It grows and shrinks
    /// following the number of panes, and the thread of a shrunk element stops on `Drop`. Because
    /// `Drop` reliably stops it, releasing at application exit is left to RAII as well.
    pub dir_watchers: Vec<Option<ActiveDirWatcher>>,

    /// The following of the search result list (`search://`) of each pane (#2250). Attached only
    /// when the displayed tab is a search result and is a following target
    /// ([`FileSystem::as_live_search`](crate::domain::file_system::FileSystem::as_live_search)
    /// is `Some`), and `None` when it does not apply, while paused, or when a non-search location
    /// is displayed. Like `dir_watchers`, it grows and shrinks following the number of panes, and
    /// the thread of a shrunk element stops on `Drop`.
    pub search_watchers: Vec<Option<ActiveSearchWatch>>,

    /// How auto-refresh (directory watching) takes effect (#1375). Holds the paused state and the
    /// tuning resolved from the settings (debounce window, item count threshold, exclusion
    /// patterns). The 2 places that attach a watch
    /// ([`DirWatcherController::reattach_watcher`] and `TreeController::desired_tree_watch_paths`)
    /// look only at this. For details see [`watch_state`](super::watch_state).
    ///
    /// [`DirWatcherController::reattach_watcher`]: super::DirWatcherController::reattach_watcher
    pub watch: super::watch_state::WatchState,

    /// The base point of continuous path sync (#1432). While it is `Some`, sync mode is on. It
    /// holds the locations of both panes at the time it was turned on, and is the material for
    /// calculating the destination of following (`application::nav_sync`). Session-only (not
    /// saved to the config), and dropped when switching to a single pane.
    pub nav_sync: Option<crate::application::nav_sync::NavSyncBase>,

    /// The always-hidden patterns common to all folders (#1457). Holds the matcher built from the
    /// settings and a session-only temporary-release flag. The resolution point of listing
    /// ([`DirectoryListingController::resolve_visibility`]) looks only at this. For details see
    /// [`global_hide_state`](super::global_hide_state).
    ///
    /// [`DirectoryListingController::resolve_visibility`]: super::DirectoryListingController::resolve_visibility
    pub global_hide: super::global_hide_state::GlobalHideState,

    /// The display settings already reflected in this window's list and tree (natural-order sort,
    /// always-auto-fit). Held per window, separately from the process-wide flag, and the
    /// reflection of a settings OK is decided by the difference from this value (#2384). For
    /// details see [`applied_view_settings`](super::applied_view_settings).
    pub applied_view: super::applied_view_settings::AppliedViewSettings,

    /// How icon fetching takes effect (#1374). Holds the decisions resolved from the settings
    /// (mode, extension specification, timeout) and the learned result of the simplification
    /// caused by timeouts. **The routes that fetch icons from the UI thread (building the tree
    /// root, plugging/unplugging drives, adding a pin, the cards of the home screen) look at
    /// this.** The background resolvers (`services.role_resolver` /
    /// `services.thumbnail_resolver`) hold a clone of the same value, and the learned result is
    /// shared among the clones. For details see [`icon_tuning`](crate::application::icon_tuning).
    pub icons: crate::application::icon_tuning::IconTuning,

    /// The local directory watch of the tree view (#537). A non-recursive watch is attached to
    /// each expanded local node (`bWatchSubtree=FALSE`), and creations/deletions/renames made
    /// externally are reflected in the tree. `reconcile_tree_watchers` re-attaches following
    /// expand/collapse and navigation. Reliably stopped on `Drop`.
    pub tree_watch: TreeWatch,

    /// The unified history stack of Undo/Redo (#541). It records all file operations, and only
    /// entries whose inverse operation is defined can be Undone. At the completion notification,
    /// it refers to `pending` and moves between the stacks.
    pub undo: super::undo_controller::UndoState,

    /// The shell context menu being shown (#797). Set just before `TrackPopupMenu` on a
    /// right-click of a local/SMB selection, and returned to `None` right after it ends. While the
    /// menu is shown, WndProc forwards `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` /
    /// `WM_MENUCHAR` here, and leaves the lazy creation of submenus such as "Send to" and the
    /// owner-draw to `IContextMenu2/3`.
    pub active_shell_menu:
        Option<crate::presentation::itemviews::shell_context_menu::ShellContextMenu>,

    /// State related to the clipboard (#872). Holds the set of absolute paths being cut (dimmed)
    /// and the sequence number right after our own last `OleSetClipboard`. The `CutDecorator`
    /// attached to each list model dims the rows in the set, and clears it when the clipboard is
    /// replaced (`WM_CLIPBOARDUPDATE`). At exit it flushes only if the data we put there is still
    /// current.
    pub clipboard: crate::presentation::itemviews::clipboard::ClipboardState,

    /// The resolved color table of per-extension coloring and the grayed-out display of hidden
    /// files (#865). The `FileColorDecorator` attached to each list model shares a reference to
    /// it. Theme re-application (`LayoutController::apply_theme_all`) rebuilds its contents from
    /// the current tokens and settings, so the models need not be rebuilt when the theme/settings
    /// change (the next repaint gets the new colors).
    pub file_colors: crate::presentation::itemviews::file_colors::FileColorState,

    /// The color table of the item-state overlay (#479) and the per-directory scan results. The
    /// `OverlayDecorator` attached to each list model shares a reference to it. The colors are
    /// rebuilt by theme re-application (`LayoutController::apply_theme_all`), and the scan results
    /// are put in by `OverlayController::handle_scanned`.
    pub overlay_badges: crate::presentation::itemviews::overlay_badges::OverlayBadgeState,

    /// The overlay scans in progress (#479). A mark so that a worker is not started twice for the
    /// same directory.
    pub overlay_scan: super::overlay_controller::OverlayScanState,

    /// The color table of file tags (#1317) and the assignment store. The `TagDecorator` attached
    /// to each list model shares a reference to it. The colors are rebuilt by theme re-application
    /// (`LayoutController::apply_theme_all`), and the assignments are held by `TagManager`, so the
    /// models need not be rebuilt when tags are attached or detached.
    pub tags: crate::presentation::itemviews::tag_badges::TagState,

    /// The target-resolution job of a link item (`.lnk` / `.url`) in progress (#1054).
    /// `(submitting pane, JobId)`.
    ///
    /// Resolution can be kept waiting by an unresponsive target, so it is canceled by the next
    /// "Open" and by navigation **of the submitting pane**
    /// (`NavigationController::request_navigation`), and the stale result is discarded. The
    /// receiving side adopts only a result whose `JobId` matches this value.
    ///
    /// It holds the submitting pane as well **so that moving another pane does not drag this
    /// resolution along** (#1106). Since there is only one in the whole UI, discarding it without
    /// looking at the pane would cause: "while pane 0 waits for a link to resolve, moving pane 1
    /// makes pane 0's 'Open' end unresponsive" (that operation has been realistic since #1054
    /// moved resolution to the background). The same form as [`in_flight_duplicate_name`]
    /// (#1087).
    ///
    /// [`in_flight_duplicate_name`]: Self::in_flight_duplicate_name
    pub in_flight_shortcut: Option<(usize, crate::application::job_manager::JobId)>,

    /// The unique-name resolution job of a duplicate in progress (#1087).
    /// `(submitting pane, JobId)`.
    ///
    /// Resolution becomes a synchronous HTTP call on a cloud FS and can be kept waiting, so it is
    /// canceled by the next duplicate and by navigation **of the submitting pane**, and the stale
    /// result is discarded. The receiving side adopts only a result whose `JobId` matches (if it
    /// does not match, a newer request is running, so the input dialog is not opened twice).
    ///
    /// It holds the submitting pane as well **so that moving another pane does not drag this
    /// resolution along**. Since there is only one in the whole UI, discarding it without looking
    /// at the pane would cause: "while pane 0 waits for a duplicate to resolve, moving pane 1
    /// makes pane 0's input dialog silently fail to open" (that operation has been realistic since
    /// #1087 made the UI respond during resolution).
    pub in_flight_duplicate_name: Option<(usize, crate::application::job_manager::JobId)>,

    /// The drag source frozen just before a spring transition (#902).
    ///
    /// A drag whose source derives from the selection (the virtual drag of clouds/archives #597,
    /// the manual internal D&D) reads **the selection of the then-active pane** as the source at
    /// drop time. A spring transition rebuilds that pane's list and selection, so without freezing
    /// it turns into "a different file gets transferred".
    ///
    /// It is raised only by [`FileOperationController::freeze_drag_source`] (just before a spring
    /// transition, once per drag). It is read in 2 places, `drop_effect_at` /
    /// `handle_internal_drop`. **It is always cleared at the start of a drag**
    /// ([`FileOperationController::clear_drag_source`]), so a freeze never crosses a drag
    /// boundary. A drag derived from `CF_HDROP` (local, external) has its source fixed at the start
    /// of the drag, so it does not read this value.
    ///
    /// [`FileOperationController::freeze_drag_source`]:
    ///     crate::presentation::windows::window_state::FileOperationController::freeze_drag_source
    /// [`FileOperationController::clear_drag_source`]:
    ///     crate::presentation::windows::window_state::FileOperationController::clear_drag_source
    pub frozen_drag_source: Option<FrozenDragSource>,

    /// Whether the drag in progress started by **grabbing a pin node** of the tree (#1899).
    ///
    /// A D&D inside the Pinned section is a **reorder**, not a transfer (a pin is a registration
    /// record, not the folder it points to — the same vocabulary as #1755, where `Delete` is the
    /// unpinning). The destination alone is not enough for that decision: dragging a local pin is
    /// an OLE drag of `CF_HDROP`, so it **cannot be told apart from a drag that brought the same
    /// folder from Explorer**.
    ///
    /// It is raised in one place, the drag start point
    /// ([`FileOperationController::arm_pinned_drag`]), and writes `None` if the grabbed node is
    /// not a pin. **It is lowered at the end of the drag** — for OLE, when
    /// `try_begin_external_drag` returns from the modal loop; for the manual internal D&D,
    /// `finish_drag` / `cancel_drag`. If it were left unlowered, "dragging from Explorer while a
    /// pin is selected" would turn into a reorder.
    ///
    /// [`FileOperationController::arm_pinned_drag`]:
    ///     crate::presentation::windows::window_state::FileOperationController::arm_pinned_drag
    pub pinned_drag_source: Option<PinnedDragSource>,

    /// A note of the real-entity paths that were marked before the previous file operation
    /// (#1394). One slot per window, holding only the previous generation. Not persisted. For
    /// details see [`mark_memory`](super::mark_memory).
    pub mark_memory: Option<super::mark_memory::SavedMarks>,
}

/// A drag that grabbed a pin node of the tree (#1899).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PinnedDragSource {
    /// The HWND of the tree view that was grabbed. It is a reorder **only when the drop target is
    /// the same tree**.
    pub view: windows::Win32::Foundation::HWND,
    /// The canonical URL of the pin that was grabbed (the same form as the one
    /// `PinnedFolderManager` holds).
    pub url: String,
}

/// The set of drag sources frozen just before a spring transition (#902).
///
/// Each field is the value of the existing derivation expression evaluated as it is at freeze
/// time, and corresponds one to one with the behavior when there is no freeze. The source FS is
/// **one for both the permission decision and the submission** (#1252) — holding them separately
/// would carry over to the frozen side the mismatch where the cursor says "not allowed" yet the
/// submission goes through (or the reverse).
#[derive(Clone)]
pub struct FrozenDragSource {
    /// The transfer targets shared by the permission decision (`drop_effect_at`) and the
    /// submission (`handle_internal_drop`) (the result of `selection_transfer_sources`; per item
    /// `(boundary path, display name, source FS)`). `None` is a combination that cannot be a
    /// transfer source (the target FS cannot be resolved), and both treat it as "not allowed".
    pub sources: Option<Vec<crate::domain::file_system::TransferSource>>,
    /// Whether the selection contains a root (a drive / the root of a cloud service / a section
    /// heading) (#1164).
    pub contains_root: bool,
    /// Whether the selection is the root of a "synced folder" (#2440, the result of
    /// `synced_root_selection`). If true, a move is rejected and the default effect becomes copy.
    /// Re-reading from the raw state after the transition would find the current item and the
    /// focus changed, so it is fixed at freeze time.
    pub synced_roots: bool,
    /// The restore destination for Undoing a move (the result of `selection_src_parent`). `None`
    /// means the restore destination cannot be determined uniquely (synthetic list = each item
    /// has a different parent), and that move is recorded as irreversible.
    pub src_parent: Option<std::path::PathBuf>,
    /// The table of source keys for transfer following (#1319) (the result of
    /// `selection_transfer_sources_with_tag_keys`, #2069). `tag_keys` is a different thing: it is
    /// for the assignment on a drop onto a tag node (#1770).
    pub transfer_tag_keys: crate::application::tag_follow::TagSourceKeys,
    /// The identity keys of the target that a drop onto a tag node (#1770) assigns to (the result
    /// of `TagController::drag_source_keys`). **It holds the keys themselves** — `sources` is in
    /// the FS boundary form, so re-deriving from it after the transition would give different
    /// keys for flat-ID clouds and connection file systems.
    pub tag_keys: Vec<String>,
}

/// The folder watch attached to one pane. Holds the watched path and is used to decide not to
/// needlessly re-attach for a re-attachment to the same path (refresh etc.).
pub struct ActiveDirWatcher {
    pub path: std::path::PathBuf,
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// The normalized file system event list accumulated by the watch thread (#548). On receiving
    /// `AppMessage::FsChanged` the receiving side drains it and applies it to the list as a diff
    /// (on Overflow, it falls back to a full re-listing).
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
    /// The watch of the **parent directory** of the displayed folder (#552). A self-watcher does
    /// not report the deletion/rename of itself, so the parent is watched as well and sends only a
    /// "something changed" notification (`events=None`). On the notification the receiving side
    /// checks that the displayed folder exists, and if it is gone falls back to the nearest
    /// ancestor. `None` when there is no parent (a drive root) or creation failed.
    pub parent_watcher: Option<Box<dyn crate::domain::watcher::DirectoryWatch>>,
}

/// The following of the search result list attached to one pane (#2250). Holds the displayed
/// `listing` (`VirtualPath::Search` etc.) and a recursive watch per origin, and is used to decide
/// not to needlessly re-attach for a re-attachment to the same `listing` and the same origin list
/// (the same form as [`ActiveDirWatcher`]).
pub struct ActiveSearchWatch {
    pub listing: crate::domain::virtual_path::VirtualPath,
    pub roots: Vec<SearchRootWatch>,
    /// The cancel mark handed to the background re-matching (`nf-search-rematch`). Raised on
    /// `Drop` when this following is detached (re-attached, released, or the pane deleted). The
    /// re-matching can run long scanning under a folder that was brought in or reading for
    /// `content:`, and meanwhile it holds the claim ticket (`StatKey::List`) of the diff
    /// application of the same pane — without canceling, even if the pane moves to an ordinary
    /// folder, the auto-refresh of the destination stops until the re-matching ends (self-review
    /// medium).
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for ActiveSearchWatch {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The recursive watch for one origin of an [`ActiveSearchWatch`].
pub struct SearchRootWatch {
    pub root: std::path::PathBuf,
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// The normalized [`FsEvent`](crate::domain::watcher::FsEvent) list accumulated by the watch
    /// thread (#2250). On receiving `AppMessage::FsChanged` the receiving side drains it and turns
    /// it into changes to the search result list with
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// (on `Overflow`, it falls back to a full re-listing).
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
}

/// The non-recursive watches attached to the tree (#537 / #549). Holds a watcher per expanded
/// local directory, and re-attaches keyed by path. Each watcher accumulates changes into its own
/// `events` (a normalized [`FsEvent`] list), and the receiving handler drains per parent
/// directory (= the map key) and applies them to the child nodes as a diff (#549). On `Drop`
/// each watcher is reliably stopped.
#[derive(Default)]
pub struct TreeWatch {
    pub watchers: std::collections::HashMap<std::path::PathBuf, TreeNodeWatcher>,
}

/// The watch attached to one node of the tree (an expanded local directory) and its change event
/// list. The watch root = the parent directory path, so the base name each [`FsEvent`] of
/// `events` carries corresponds directly to the name of a child right under it.
pub struct TreeNodeWatcher {
    pub watcher: Box<dyn crate::domain::watcher::DirectoryWatch>,
    /// The normalized file system event list accumulated by the watch thread (#549). On receiving
    /// `AppMessage::TreeFsChanged` the receiving side drains it and applies it to the child nodes
    /// as a diff (on Overflow, it falls back to a full re-listing).
    pub events: std::sync::Arc<std::sync::Mutex<Vec<crate::domain::watcher::FsEvent>>>,
}

pub struct WindowState {
    pub ui: UIState,
    pub services: WindowServices,
}

impl WindowState {
    /// Whether the header band's Mica is regarded as effectively enabled (#833).
    ///
    /// Even if the OS accepted Mica ([`LayoutState::header_mica_active`]), while the Omnibar is
    /// in an edit-type mode (every mode other than Breadcrumb = those where `uses_edit_control` is
    /// true) the system COMBOBOX fades on the glass of the extended frame. So during editing it is
    /// regarded as effectively disabled and the band is made opaque (the decisions of frame
    /// extension 0, the parent's band painting and the switching of the child's glass drawing are
    /// gathered into this one place).
    pub fn header_mica_effective(&self) -> bool {
        self.ui.layout_state.header_mica_active
            && !self.ui.ui_components.omnibar_mode.uses_edit_control()
    }

    /// The total height of the header band (px). Derived from the toolbar's visibility (#1505) and
    /// the current DPI.
    ///
    /// **Everything that reads the band height goes through here** (the layout, the band clearing
    /// of the parent `WM_PAINT`, the frame extension of Mica, `apply_header_backdrop`). Calling
    /// `layout::header_band_height` directly would leave only the side that forgot to pass
    /// `show_toolbar` with the stale height, and the band paint, the glass and the top edge of the
    /// content would disagree.
    pub fn header_band_height(&self) -> i32 {
        crate::presentation::constants::layout::header_band_height(
            self.ui.theme_state.theme.dpi,
            self.ui.layout_state.show_toolbar,
            self.ui.layout_state.show_folder_bar,
        )
    }

    /// The height occupied by the status bar band (px). 0 if hidden (#1505).
    ///
    /// The counterpart of [`Self::header_band_height`]. The content bottom edge of the layout and
    /// the bottom margin of toasts look at the same value.
    pub fn status_bar_band_height(&self) -> i32 {
        crate::presentation::constants::layout::status_bar_band_height(
            self.ui.theme_state.theme.dpi,
            self.ui.layout_state.show_status_bar,
        )
    }

    /// The height occupied by the status bar band (96 DPI logical px). The bottom margin of toasts
    /// uses this one (because `ToastManager` applies DPI scaling itself).
    pub fn status_bar_band_height_dip(&self) -> i32 {
        crate::presentation::constants::layout::status_bar_band_height_dip(
            self.ui.layout_state.show_status_bar,
        )
    }

    /// Resolves the operation confirmation policy (#1484) from the settings.
    ///
    /// **This is the only place that reads it.** It is resolved right before an operation is
    /// started (the same convention as `transfer_policy`), so it takes effect from the first time
    /// after a change in the settings dialog.
    ///
    /// **Do not call it from a hot path that runs on every keystroke** —
    /// `StatusUiController::command_context` is rebuilt every time the selection moves, so mixing
    /// this in would put TOML parsing on the UI thread on every arrow-key press (#1266). That is
    /// why this setting is not reflected in the grayed-out display of commands: it takes the side
    /// that does less harm than "it can run but cannot be pressed" (the policy of #1274).
    ///
    /// When there is no config repository (tests, before initialization), it is the default =
    /// the current behavior.
    pub fn confirmation_policy(&self) -> crate::domain::confirm_policy::ConfirmationPolicy {
        self.services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().confirmation_policy())
            .unwrap_or_default()
    }
}
