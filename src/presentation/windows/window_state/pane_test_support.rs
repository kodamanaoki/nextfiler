//! Shared test helpers for the pane controllers (the #889 split).
//!
//! `create_test_state` and the like used to live together in the `mod tests` of
//! `pane_controller.rs` before the split; they are gathered here so that the tests of every
//! controller can use them. Each controller file keeps only the tests of its own concern, and the
//! common parts — state creation and mock insertion — are moved here.

#![allow(dead_code)]

use super::UIState;
use super::WindowState;
use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::state::WindowServices;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::navigator::{NavCommit, NavKind};
use crate::domain::FileItem;
use crate::domain::archive_provider::ArchiveFileSystemFactory;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::Pane;
use crate::presentation::theme::Theme;
use crate::tests::mocks::{
    CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem, MockListView,
    MockViewFactory,
};
use std::path::PathBuf;
use std::sync::Arc;

/// Creates a test `WindowState` with the given `MockFileSystem` set up in both the Pane and the
/// WindowServices.
pub(crate) fn create_test_state_with_fs(fs: Arc<MockFileSystem>) -> WindowState {
    create_test_state_observing_dialogs(fs).0
}

/// Creates the same state as [`create_test_state_with_fs`] and also returns the
/// `MockDialogService` that was set up. For tests that want to observe error notifications
/// (`ErrorPresenter::notify_parts` falls back to a dialog when `toast_manager` is not set).
pub(crate) fn create_test_state_observing_dialogs(
    fs: Arc<MockFileSystem>,
) -> (WindowState, Arc<MockDialogService>) {
    let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let dialog_service = Arc::new(MockDialogService::new());
    let view_factory = Arc::new(MockViewFactory);
    let archive_factory = Box::new(MockFactory {});
    let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
    let sftp_connections = crate::infrastructure::sftp_filesystem::SftpConnections::for_test();
    let ftp_connections = crate::infrastructure::ftp_filesystem::FtpConnections::for_test();
    let webdav_connections =
        crate::infrastructure::webdav_filesystem::WebDavConnections::for_test();
    let s3_connections = crate::infrastructure::s3_filesystem::S3Connections::for_test();
    let seafile_connections =
        crate::infrastructure::seafile_filesystem::SeafileConnections::for_test();
    let mega_connections = crate::infrastructure::mega_filesystem::MegaConnections::for_test();
    let wpd_devices = crate::infrastructure::wpd_filesystem::WpdDevices::for_test();
    let tab_decoration_manager =
        Arc::new(crate::application::tab_decoration_manager::TabDecorationManager::new());

    let pane = Pane::new(
        VirtualPath::from_physical(PathBuf::from("C:\\")),
        fs.clone(),
        fs.clone(),
        cloud_fs.clone(),
        Arc::new(crate::application::auth_services::AuthServices::new()),
        sftp_connections.clone(),
        ftp_connections.clone(),
        webdav_connections.clone(),
        s3_connections.clone(),
        seafile_connections.clone(),
        mega_connections.clone(),
        wpd_devices.clone(),
        archive_factory.clone_box(),
        Vec::new(),
        tab_decoration_manager.clone(),
    );

    let state = WindowState {
        ui: UIState {
            pane_manager: PaneManager::new(pane),
            tree_view_state: TreeViewState::default(),
            layout_state: LayoutState::default(),
            ui_components: UIComponents::default(),
            theme_state: ThemeState::new(Theme::new(&None)),
            search_state: SearchState::default(),
            pending_prefix: Default::default(),
            migemo: Default::default(),
            disk_space: Default::default(),
            drive_cycle_seq: 0,
            drive_cycle_pending: None,
            home_load: Default::default(),
            folder_existence: Default::default(),
            fs_event_stat: Default::default(),
            wpd_device_watch: Default::default(),
            main_window: None,
            processing_tasks_count: 0,
            progress_dialogs: Default::default(),
            current_op_label: None,
            pending_op_labels: Default::default(),
            job_history: Default::default(),
            pending_apply_view_props: Default::default(),
            pending_unblock: Default::default(),
            pending_folder_sync: Default::default(),
            pending_file_verify: Default::default(),
            pending_create_checksum: Default::default(),
            pending_verify_checksum: Default::default(),
            pending_analyze_text: Default::default(),
            pending_convert_text: Default::default(),
            pending_rotate_images: Default::default(),
            pending_transfer_report: Default::default(),
            archive_prompt: Default::default(),
            folder_size: None,
            pending_duplicate_scan: Default::default(),
            pending_export_list: Default::default(),
            pending_create_dirs: Default::default(),
            pending_create_files: Default::default(),
            pending_copy_dir_tree: Default::default(),
            pending_compare_mark: Default::default(),
            pending_diff_fetch: Default::default(),
            remote_edits: Default::default(),
            queued_properties: Default::default(),
            remote_opens: Default::default(),
            pending_filtered_delete: Default::default(),
            pending_paste_move: Default::default(),
            pending_paste_temp: Default::default(),
            pending_move_into_new_dir: Default::default(),
            pending_enter_created_dir: Default::default(),
            command_sequence: None,
            last_focused_hwnd: None,
            toast_manager: None,
            roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
            tip_thumb_job: None,
            panels: Vec::new(),
            dir_watchers: Vec::new(),
            search_watchers: Vec::new(),
            watch: Default::default(),
            nav_sync: None,
            global_hide: Default::default(),
            applied_view: Default::default(),
            icons: Default::default(),
            tree_watch: Default::default(),
            undo: Default::default(),
            active_shell_menu: None,
            clipboard: Default::default(),
            file_colors: Default::default(),
            overlay_badges: Default::default(),
            overlay_scan: Default::default(),
            tags: Default::default(),
            in_flight_shortcut: None,
            in_flight_duplicate_name: None,
            frozen_drag_source: None,
            pinned_drag_source: None,
            mark_memory: None,
        },
        services: WindowServices {
            shared: None,
            job_manager: None,
            auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
            history_manager,
            registered_folder_manager: Arc::new(
                crate::application::registered_folder_manager::RegisteredFolderManager::new(),
            ),
            tab_decoration_manager: tab_decoration_manager.clone(),
            config_repository: None,
            tag_repository: None,
            tab_set_repository: None,
            folder_size_cache: None,
            folder_size_cache_repository: None,
            file_system: fs.clone(),
            shell_fs: fs,
            cloud_fs: cloud_fs.clone(),
            sftp_connections: sftp_connections.clone(),
            ftp_connections: ftp_connections.clone(),
            webdav_connections: webdav_connections.clone(),
            s3_connections: s3_connections.clone(),
            seafile_connections: seafile_connections.clone(),
            mega_connections: mega_connections.clone(),
            wpd_devices: wpd_devices.clone(),
            file_operation_notifier: notifier,
            list_directory_notifier: Arc::new(
                crate::application::job_manager::NoopListDirectoryNotifier,
            ),
            tree_expansion_notifier: Arc::new(
                crate::application::job_manager::NoopTreeExpansionNotifier,
            ),
            role_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopRoleResolvedNotifier,
            ),
            sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            preview_ready_notifier: Arc::new(
                crate::application::job_manager::NoopPreviewReadyNotifier,
            ),
            shortcut_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopShortcutResolvedNotifier,
            ),
            duplicate_name_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopDuplicateNameResolvedNotifier,
            ),
            folder_size_notifier: Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            metadata_scan_notifier: Arc::new(
                crate::application::job_manager::NoopMetadataScanNotifier,
            ),
            info_metadata_notifier: Arc::new(
                crate::application::job_manager::NoopInfoMetadataNotifier,
            ),
            info_links_notifier: Arc::new(crate::application::job_manager::NoopInfoLinksNotifier),
            link_info_reader: Arc::new(crate::infrastructure::link_info::NativeLinkInfoReader),
            shortcut_resolver: Arc::new(crate::infrastructure::shortcut::NativeShortcutResolver),
            preview_resolver: Arc::new(
                crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
            ),
            role_resolver: Arc::new(
                crate::infrastructure::system_icon::DefaultRoleResolver::default(),
            ),
            thumbnail_resolver: Arc::new(crate::infrastructure::thumbnail::ThumbnailResolver::new()),
            sync_status_resolver: Arc::new(crate::infrastructure::sync_status::SyncStatusResolver),
            zone_id_resolver: Arc::new(crate::infrastructure::zone_identifier::ZoneIdResolver),
            metadata_resolver: Arc::new(crate::infrastructure::item_metadata::MetadataResolver),
            // The state overlay providers are not registered for the test panes. If they were,
            // every test that builds a file list would start an external process.
            overlay_providers: Arc::new(
                crate::application::overlay_provider::OverlayProviderRegistry::new(),
            ),
            archive_factory,
            archive_providers: Vec::new(),
            archive_encoding: Arc::new(
                crate::application::archive_encoding::ArchiveEncoding::default(),
            ),
            archive_password: Arc::new(crate::application::archive_password::ArchivePassword::new()),
            dialog_service: dialog_service.clone(),
            view_factory,
            jump_list_publisher: Arc::new(crate::domain::jump_list::NoopJumpListPublisher),
            published_jump_list: None,
            jump_list_recent_enabled: true,
        },
    };
    (state, dialog_service)
}

/// Adds a second pane to `state` (the active location is `C:\`, and the FS is the same as the
/// first pane's).
///
/// For tests that verify that "an operation of another pane does not drag in the wait of the
/// pane it was submitted from" (the duplicate unique-name resolution of #1087 / the link target
/// resolution of #1106). With a single-pane state, a cancel that ignores the pane and one that
/// looks at the pane cannot be told apart, and this kind of bug slips through.
pub(crate) fn push_second_pane(state: &mut WindowState) {
    push_second_pane_at(state, "C:\\");
}

/// [`push_second_pane`] whose pane starts at `path` — for tests where the two panes must be told
/// apart by their location (the destination base of #3035).
pub(crate) fn push_second_pane_at(state: &mut WindowState, path: &str) {
    let pane = Pane::new(
        VirtualPath::from_physical(PathBuf::from(path)),
        state.services.file_system.clone(),
        state.services.file_system.clone(),
        state.services.cloud_fs.clone(),
        state.services.auth_services.clone(),
        state.services.sftp_connections.clone(),
        state.services.ftp_connections.clone(),
        state.services.webdav_connections.clone(),
        state.services.s3_connections.clone(),
        state.services.seafile_connections.clone(),
        state.services.mega_connections.clone(),
        state.services.wpd_devices.clone(),
        state.services.archive_factory.clone_box(),
        Vec::new(),
        state.services.tab_decoration_manager.clone(),
    );
    state.ui.pane_manager.panes.push(pane);
}

/// Creates a test `WindowState` with an empty `MockFileSystem` set up (the active location is
/// `C:\`).
pub(crate) fn create_test_state() -> WindowState {
    create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])))
}

/// A `ListDirectoryNotifier` that only records the path of a listing request.
struct CapturingListNotifier {
    tx: std::sync::Mutex<std::sync::mpsc::Sender<VirtualPath>>,
}

impl crate::application::job_manager::ListDirectoryNotifier for CapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self.tx.lock().unwrap().send(completion.path);
    }
}

/// Sets up a `JobManager` that runs listing jobs and returns **the receiver of the submitted
/// paths** (the standard pattern of #977).
///
/// A test `WindowState` starts with `job_manager: None`, so without this
/// `NavigationController::request_navigation` returns before submitting the job, and
/// "where it tried to navigate to" cannot be observed (looking only at the return value, the test
/// is always green).
///
/// The listing itself may fail (the notification is sent even for a path that `MockFileSystem`
/// does not have). What one wants to see is **the requested path**, not the listing result.
pub(crate) fn attach_listing_job_manager(
    state: &mut WindowState,
) -> std::sync::mpsc::Receiver<VirtualPath> {
    let (tx, rx) = std::sync::mpsc::channel();
    state.services.job_manager = Some(
        crate::application::job_manager::JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(CapturingListNotifier {
                tx: std::sync::Mutex::new(tx),
            }),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ),
    );
    rx
}

/// A test ConfigStore whose `load()` returns a fixed `AppConfig` (saves are discarded).
pub(crate) struct FixedConfigStore(pub(crate) crate::domain::config::AppConfig);

impl crate::domain::config::ConfigStore for FixedConfigStore {
    fn load(&self) -> crate::domain::config::AppConfig {
        self.0.clone()
    }
    fn save(
        &self,
        _config: &crate::domain::config::AppConfig,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}

/// A test ConfigStore that remembers the saved `AppConfig`. `load()` returns **the content saved
/// last**, so save → reload (i.e. the restore when a folder is reopened) can be followed with a
/// single instance.
///
/// [`FixedConfigStore`] discards saves, so "was it saved" cannot be observed with it. Tests whose
/// requirement is the persistence itself (the per-folder settings of the #478 family) use this
/// one.
pub(crate) struct RecordingConfigStore(
    pub(crate) std::sync::Mutex<crate::domain::config::AppConfig>,
);

impl RecordingConfigStore {
    pub(crate) fn new() -> Self {
        Self(std::sync::Mutex::new(
            crate::domain::config::AppConfig::default(),
        ))
    }
}

impl crate::domain::config::ConfigStore for RecordingConfigStore {
    fn load(&self) -> crate::domain::config::AppConfig {
        self.0.lock().unwrap().clone()
    }
    fn save(
        &self,
        config: &crate::domain::config::AppConfig,
    ) -> Result<(), Box<dyn std::error::Error>> {
        *self.0.lock().unwrap() = config.clone();
        Ok(())
    }
}

pub(crate) fn mk_item(name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("C:\\{}", name)),
        FileType::File,
        0,
        None,
        0,
    )
}

/// Inserts an observable `MockListView` into the active tab and returns an Arc to peek at the
/// model items.
pub(crate) fn attach_mock_list_view(
    state: &mut WindowState,
) -> Arc<std::sync::Mutex<Vec<FileItem>>> {
    attach_mock_list_view_observed(state).0
}

/// Does the same insertion as [`attach_mock_list_view`] and also returns an Arc to peek at the
/// state of the in-view placeholder (#897). For tests that verify the transitions along the
/// listing lifecycle.
pub(crate) fn attach_mock_list_view_observed(
    state: &mut WindowState,
) -> (
    Arc<std::sync::Mutex<Vec<FileItem>>>,
    Arc<std::sync::Mutex<crate::presentation::itemviews::item_list_view::ViewPlaceholder>>,
) {
    attach_mock_list_view_observed_on(state, 0)
}

/// The pane-specified version of [`attach_mock_list_view_observed`] (#1961).
///
/// In the form where the left and right panes **hit the same failure at the same time** (opening
/// the same encrypted archive in dual pane), the opposite pane needs a view too — the side that
/// raises the placeholder can only write to a tab that has a `list_view`, so inserting only one
/// lets "the opposite pane shows nothing" slip through.
pub(crate) fn attach_mock_list_view_observed_on(
    state: &mut WindowState,
    pane_idx: usize,
) -> (
    Arc<std::sync::Mutex<Vec<FileItem>>>,
    Arc<std::sync::Mutex<crate::presentation::itemviews::item_list_view::ViewPlaceholder>>,
) {
    let mock = MockListView::new();
    let model_items = mock.model_items.clone();
    let placeholder = mock.placeholder.clone();
    state.ui.pane_manager.panes[pane_idx]
        .active_tab_mut()
        .list_view = Some(Box::new(mock));
    (model_items, placeholder)
}

/// An observation handle for peeking, even after it is inserted into the mock, at the viewport
/// window of a view (file list / tree) — the half-open range `[start, end)` of display indexes
/// (#1104 / #1116). `None` means no window.
pub(crate) type ViewportHandle = Arc<std::sync::Mutex<Option<(usize, usize)>>>;

/// The version of [`attach_mock_list_view`] with a viewport (#1116). Inserts a `MockListView`
/// that shows only the first `rows` rows and returns the observation handle of the window (the
/// movement of the window can be peeked at even after it is put in a `Box`).
///
/// The caller loads the model (with `apply_items_to_pane` etc.). The number of rows of the window
/// stays `rows` regardless of the number of model items, and only the position moves, by the
/// programmatic scroll of `ensure_visible`.
pub(crate) fn attach_mock_list_view_with_viewport(
    state: &mut WindowState,
    rows: usize,
) -> ViewportHandle {
    let mock = MockListView::new();
    mock.set_viewport(0, rows);
    let viewport = mock.viewport.clone();
    state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    viewport
}

/// The **stable ID shifted** version of [`attach_mock_list_view_with_viewport`] (#1121). Makes the
/// stable ID "display index + `stable_id_base`", so that a test pins whether the driving side
/// uses the display index or the stable ID as the key of role resolution.
///
/// The stable ID of the real model is the source index, and after a saved sort is applied or
/// after `append_items` it **does not match** the display index. With a mock that stays the
/// identity, the mix-up of using the display index in place of the stable ID (the misapplication
/// of #548, where the resolved result lands on a different row) slips through.
pub(crate) fn attach_mock_list_view_with_viewport_and_stable_base(
    state: &mut WindowState,
    rows: usize,
    stable_id_base: usize,
) -> ViewportHandle {
    let mock = MockListView::new();
    mock.set_viewport(0, rows);
    mock.set_stable_id_base(stable_id_base);
    let viewport = mock.viewport.clone();
    state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    viewport
}

/// A role resolution backend that does not call Win32 (`SHGetFileInfoW` / shell properties). For
/// tests whose only concern is "which row it was submitted to" (#1104 / #1116 / #1105). The
/// resolved value may be fixed per kind.
pub(crate) struct StubRoleResolver;

impl crate::application::roles_updater::RoleResolver for StubRoleResolver {
    fn resolve(
        &self,
        _item: &crate::application::roles_updater::RoleItem,
        kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, crate::domain::error::AppError> {
        use crate::application::roles_updater::{RoleKind, RoleValue};
        Ok(match kind {
            RoleKind::SyncStatus => RoleValue::SyncStatus(None),
            RoleKind::ZoneId => RoleValue::ZoneId(None),
            RoleKind::Metadata => RoleValue::Metadata(None),
            _ => RoleValue::Icon(crate::application::item_model::IconRef::plain(0)),
        })
    }
}

/// Puts the state in a form where the submission of role resolution jobs can be observed. Inserts
/// a real `JobManager` (result notifications are Noop) and a stub backend. A submission is
/// recorded as in-flight, so it can be observed without waiting for the job to finish (#1104 /
/// #1116).
///
/// The backends of the sync state (#1105) and the zone (#1373) are replaced as well. Without
/// that, the worker threads of a test would go and open the shell property store / the
/// `Zone.Identifier` stream against real paths.
pub(crate) fn enable_role_resolve_jobs(state: &mut WindowState) {
    state.services.job_manager = Some(crate::application::job_manager::JobManager::new(Arc::new(
        CapturingFileOperationNotifier::new(),
    )));
    state.services.role_resolver = Arc::new(StubRoleResolver);
    state.services.sync_status_resolver = Arc::new(StubRoleResolver);
    state.services.zone_id_resolver = Arc::new(StubRoleResolver);
    state.services.metadata_resolver = Arc::new(StubRoleResolver);
    state.services.link_info_reader = Arc::new(StubLinkInfoReader);
}

/// Loads `items` into a file list where only the first `rows` rows are visible, and puts role
/// resolution in the state "already seeded with the visible range at that moment" (#1116). It
/// goes through the listing completion route (`apply_items_to_pane`) as it is, so the submitted
/// range is the same "visible range + buffer" as in the real app. The return value is the
/// observation handle of the window.
pub(crate) fn seed_list_with_viewport(
    state: &mut WindowState,
    items: Vec<FileItem>,
    rows: usize,
) -> ViewportHandle {
    let viewport = attach_mock_list_view_with_viewport(state, rows);
    enable_role_resolve_jobs(state);
    super::DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
        .expect("apply_items_to_pane should succeed");
    viewport
}

/// An observation handle for peeking at the asynchronously resolved cell text (#1105) even after
/// the mock is put in a `Box`.
pub(crate) type CellTextsHandle = Arc<
    std::sync::Mutex<
        std::collections::HashMap<
            (usize, crate::presentation::itemviews::columns::ColumnId),
            String,
        >,
    >,
>;

/// The version of [`seed_list_with_viewport`] with cell text observation (#1105). For tests that
/// verify to which stable ID and which column the result of processing `AppMessage::RoleResolved`
/// was applied.
pub(crate) fn seed_list_with_viewport_observing_cells(
    state: &mut WindowState,
    items: Vec<FileItem>,
    rows: usize,
) -> CellTextsHandle {
    seed_list_with_viewport_observing_measurement(state, items, rows).cells
}

/// A bundle of handles for peeking, even after the mock is put in a `Box`, at the computed
/// results loaded into the file list (#39 / #1426).
pub(crate) struct MeasurementHandles {
    /// The cell text of the size column (`(stable ID, column)` → display string). Only values
    /// written by a **measurement** (`apply_resolved_cell_text`) are loaded.
    pub cells: CellTextsHandle,
    /// Values restored from the persistent cache (#1415) (`(stable ID, column)` → display
    /// string). Only values written by `apply_cached_cell_text` are loaded, and it is a handle
    /// separate from `cells` (it corresponds to the `stale` mark of the real view).
    pub cached_cells: CellTextsHandle,
    /// The `(stable ID, byte count)` loaded into the comparison key (#1426).
    pub measured: Arc<std::sync::Mutex<Vec<(usize, u64)>>>,
    /// A switch that puts the state in a form where applying causes a re-sort (the real view
    /// re-sorts if it is sorted by the size column).
    pub reorder: Arc<std::sync::Mutex<bool>>,
}

/// The version of [`seed_list_with_viewport`] with computed result observation (#1105 / #1426).
/// For tests that verify whether it was applied to the display (cell text) or the comparison key
/// (a number), and with which stable ID.
pub(crate) fn seed_list_with_viewport_observing_measurement(
    state: &mut WindowState,
    items: Vec<FileItem>,
    rows: usize,
) -> MeasurementHandles {
    let mock = MockListView::new();
    mock.set_viewport(0, rows);
    let handles = MeasurementHandles {
        cells: mock.cell_texts.clone(),
        cached_cells: mock.cached_cells.clone(),
        measured: mock.measured_sizes.clone(),
        reorder: mock.measured_sizes_reorder.clone(),
    };
    state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    enable_role_resolve_jobs(state);
    super::DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
        .expect("apply_items_to_pane should succeed");
    handles
}

/// Whether icon resolution has been submitted for the row with stable ID `index` in the file list
/// of the active tab (#1116).
pub(crate) fn icon_role_submitted(state: &WindowState, index: usize) -> bool {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state.ui.roles_updater.is_in_flight(
        view_id,
        index,
        crate::application::roles_updater::RoleKind::Icon,
    )
}

/// The job ID **currently submitted** for the `kind` of stable ID `index` in the file list of the
/// active tab (#883).
///
/// For tests that build a completion notification (`RoleResolvedPayload`). In production the
/// result comes back carrying the job's own ID, and `mark_resolved` checks it against in-flight.
/// Hard-coding an ID would fail the check and make a test where "nothing happens even when the
/// notification arrives", so always take it from here. If nothing has been submitted it panics
/// (a broken premise of the test is not silently passed).
pub(crate) fn in_flight_job(
    state: &WindowState,
    index: usize,
    kind: crate::application::roles_updater::RoleKind,
) -> crate::application::job_manager::JobId {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state
        .ui
        .roles_updater
        .in_flight_job(view_id, index, kind)
        .unwrap_or_else(|| panic!("{kind:?} of stable ID {index} is not in-flight"))
}

/// Whether thumbnail generation has been submitted for the row with stable ID `index` in the file
/// list of the active tab (#534/#883). The gate is raised only for folders in grid view, so being
/// false in the Details view is itself the requirement.
pub(crate) fn thumbnail_role_submitted(state: &WindowState, index: usize) -> bool {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state.ui.roles_updater.is_in_flight(
        view_id,
        index,
        crate::application::roles_updater::RoleKind::Thumbnail,
    )
}

/// Whether cloud sync state resolution has been submitted for the row with stable ID `index` in
/// the file list of the active tab (#1105). In a folder that does not show the "Status" column,
/// being false here is itself the requirement (do not run needless shell I/O), so it is used for
/// verification in both directions, true and false.
pub(crate) fn sync_status_role_submitted(state: &WindowState, index: usize) -> bool {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state.ui.roles_updater.is_in_flight(
        view_id,
        index,
        crate::application::roles_updater::RoleKind::SyncStatus,
    )
}

pub(crate) fn nav_commit(
    path: &str,
    fs: Arc<dyn crate::domain::FileSystem>,
    kind: NavKind,
) -> NavCommit {
    NavCommit {
        path: VirtualPath::from_physical(PathBuf::from(path)),
        fs,
        kind,
        target_name: None,
    }
}

// ─── For verifying file systems that have no watching (cloud, connection) (#1310) ──────────

/// Builds a Google Drive `VirtualPath` from a sequence of `(id, display name)`.
///
/// The hierarchy of the flat-id kinds is held by the `VirtualPath` itself (`to_path_buf()`
/// returns only the trailing ID, #1164), so tests that deal with ancestors always build it in
/// this form.
pub(crate) fn gd_path(segments: &[(&str, &str)]) -> VirtualPath {
    VirtualPath::GoogleDrive {
        segments: segments
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect(),
    }
}

/// A test FS that records the calls of `try_exists` and returns `Ok(false)` only for the paths
/// put in `missing` (#1310. The observation point also moved with #2164, when the disappearance
/// check began to hit `try_exists` instead of `get_item`. `exists` delegates to `try_exists`, so
/// it sits on the same observation point and is also stopped by the gate).
///
/// The existence check runs on a background thread, so "whether it was checked" cannot be
/// observed from a return value. The means is split by the direction of observation:
///
/// - **That it was checked** is observed by sending the call into a channel and **waiting for it**
///   with [`next_probe`] (waiting with sleep becomes flaky in a slow environment).
/// - **That it was not checked** cannot be seen through the channel. "Has not arrived yet" and
///   "will not come" cannot be told apart, so the `gate` is held to stop the worker, and it is
///   seen through the claim ticket ([`folder_existence::is_in_flight`]).
///
/// [`folder_existence::is_in_flight`]: super::folder_existence::is_in_flight
pub(crate) struct ProbingFileSystem {
    calls: std::sync::Mutex<std::sync::mpsc::Sender<Probe>>,
    missing: Vec<String>,
    /// A gate that makes `try_exists` wait while it is held.
    gate: Arc<std::sync::Mutex<()>>,
}

/// One existence check received by [`ProbingFileSystem`].
///
/// `thread` is carried in order to measure "**it was not checked on the UI thread**". Looking
/// only at whether a call happened or at the order lets an implementation that runs the check
/// synchronously (the forbidden move that #1198 / #1206 got rid of) pass while staying green —
/// applying the result goes through `post_app_message`, and the `HWND` of a test is null, so
/// nothing happens and it does not show up as a difference in state.
#[derive(Debug)]
pub(crate) struct Probe {
    pub(crate) path: PathBuf,
    pub(crate) thread: std::thread::ThreadId,
}

impl crate::domain::FileSystem for ProbingFileSystem {
    fn list_directory(
        &self,
        _: &std::path::Path,
        _: &mut dyn crate::domain::file_system::ListingSink,
        _: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), crate::domain::error::AppError> {
        Ok(())
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }
    fn try_exists(&self, path: &std::path::Path) -> Result<bool, crate::domain::error::AppError> {
        // It does not proceed while the gate is held (so that whether a check happened can be
        // seen through the claim ticket).
        let _held = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Probe {
                path: path.to_path_buf(),
                thread: std::thread::current().id(),
            });
        Ok(!self.missing.contains(&path.to_string_lossy().to_string()))
    }
    fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
        Ok(vec![])
    }
    fn get_item(&self, path: &std::path::Path) -> Result<FileItem, crate::domain::error::AppError> {
        Ok(mk_item(&path.to_string_lossy()))
    }
}

/// A gate for holding back existence checks. While the test side holds `lock()`,
/// [`ProbingFileSystem::try_exists`] does not proceed.
pub(crate) type ProbeGate = Arc<std::sync::Mutex<()>>;

/// Creates a [`ProbingFileSystem`], the side that receives its `try_exists` calls, and the gate.
pub(crate) fn probing_fs(
    missing: &[&str],
) -> (
    Arc<ProbingFileSystem>,
    std::sync::mpsc::Receiver<Probe>,
    ProbeGate,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let gate: ProbeGate = Arc::new(std::sync::Mutex::new(()));
    (
        Arc::new(ProbingFileSystem {
            calls: std::sync::Mutex::new(tx),
            missing: missing.iter().map(|s| s.to_string()).collect(),
            gate: Arc::clone(&gate),
        }),
        rx,
        gate,
    )
}

/// Receives one existence check thrown by the worker. If it does not arrive, the test fails on
/// the timeout.
pub(crate) fn next_probe(rx: &std::sync::mpsc::Receiver<Probe>) -> Probe {
    rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("the worker should throw an existence check")
}

/// Whether an existence check of pane `pane_index` is in progress (whether the claim ticket is
/// raised).
pub(crate) fn existence_probe_in_flight(state: &WindowState, pane_index: usize) -> bool {
    super::folder_existence::is_in_flight(&state.ui.folder_existence, pane_index)
}

/// Whether pane `pane_index` remembers a "check request that could not be started" (#1310
/// review P2).
pub(crate) fn existence_probe_pending(state: &WindowState, pane_index: usize) -> bool {
    super::folder_existence::is_pending(&state.ui.folder_existence, pane_index)
}

/// **The test holds** the claim ticket of the existence check (i.e. creates a state where the
/// check of that pane is in progress).
///
/// "In progress" can be created without waking the worker, so the route where a check request
/// arriving later is rejected can be reproduced without a race. Dropping the return value lowers
/// the mark.
pub(crate) fn hold_existence_ticket(state: &WindowState, pane_index: usize) -> impl Drop + use<> {
    let mut held = None;
    super::folder_existence::begin_probe(&state.ui.folder_existence, pane_index, |t| {
        held = Some(t);
    });
    held.expect("the claim ticket can be taken unless a check is in progress")
}

/// Makes pane 0 show the Google Drive `segments` and sets `fs` as the current FS. The target the
/// router resolves `gdrive://` to is also made the same FS (equivalent to the signed-in state on
/// a real machine).
pub(crate) fn show_gdrive_folder(
    state: &mut WindowState,
    segments: &[(&str, &str)],
    fs: Arc<dyn crate::domain::FileSystem>,
) {
    state.services.cloud_fs.set_google_drive(Some(fs.clone()));
    let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
    nav.set_current_path_for_test(gd_path(segments));
    nav.set_current_fs_for_test(fs);
}

// ─── For verifying the full metadata scan (#1385) ────────────────────────────────────

/// An observation stand-in that serves as both the resolver and the completion notification
/// target of the metadata scan.
///
/// It is put on a real `JobManager` and run (the Win32 property store is not called). It
/// records the resolved names in order, and the value is decided from the name (a name that is
/// not in `titles` has no value). If `gated`, it waits at the first item until `open_gate` — to
/// create a state where the scan is **in flight** and cause a file list replacement or a tab
/// close during that time. The notification accumulates the completions that arrived as they are
/// (production carries them with `AppMessage::MetadataScanned`).
pub(crate) struct ScanProbe {
    asked: std::sync::Mutex<Vec<String>>,
    titles: std::collections::HashMap<String, String>,
    gate: Option<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    done: std::sync::Mutex<Vec<crate::application::job_manager::MetadataScanCompletion>>,
}

impl ScanProbe {
    pub(crate) fn new(titles: &[(&str, &str)], gated: bool) -> Arc<Self> {
        Arc::new(Self {
            asked: Default::default(),
            titles: titles
                .iter()
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect(),
            gate: gated.then(|| (std::sync::Mutex::new(false), std::sync::Condvar::new())),
            done: Default::default(),
        })
    }

    /// Lets the held-back scan proceed.
    pub(crate) fn open_gate(&self) {
        if let Some((open, cv)) = &self.gate {
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    /// Waits until the scan enters the resolution of the `count`-th item (the upper limit is the
    /// common `tests::wait::until`). A test that cancels a scan stopped at the gate cancels
    /// **after the job has actually started running** — if it cancels while the job is still in
    /// the queue, not even the first item is read, and "not read after the cancel" cannot be told
    /// apart.
    pub(crate) fn wait_until_asked(&self, count: usize) {
        crate::tests::wait::until(
            || self.asked.lock().unwrap().len() >= count,
            "the scan starts running",
        );
    }

    /// The names that have been asked to resolve so far (in the order asked).
    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// Takes out the accumulated completion notifications.
    pub(crate) fn take_done(&self) -> Vec<crate::application::job_manager::MetadataScanCompletion> {
        std::mem::take(&mut *self.done.lock().unwrap())
    }
}

impl crate::application::roles_updater::RoleResolver for ScanProbe {
    fn resolve(
        &self,
        item: &crate::application::roles_updater::RoleItem,
        kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, crate::domain::error::AppError> {
        use crate::application::roles_updater::{RoleKind, RoleValue};
        assert_eq!(kind, RoleKind::Metadata, "the scan asks only for Metadata");
        self.asked.lock().unwrap().push(item.name.clone());
        if let Some((open, cv)) = &self.gate {
            let guard = open.lock().unwrap();
            let _ = cv
                .wait_timeout_while(guard, std::time::Duration::from_secs(10), |o| !*o)
                .unwrap();
        }
        Ok(RoleValue::Metadata(self.titles.get(&item.name).map(|t| {
            Arc::new(crate::domain::item_metadata::ItemMetadata {
                title: Some(t.clone()),
                ..Default::default()
            })
        })))
    }
}

impl crate::application::job_manager::MetadataScanNotifier for ScanProbe {
    fn notify_metadata_scanned(
        &self,
        completion: crate::application::job_manager::MetadataScanCompletion,
    ) {
        self.done.lock().unwrap().push(completion);
    }
}

/// Sets up a real `JobManager` and a [`ScanProbe`] so that the submission and completion of a
/// scan can be observed.
pub(crate) fn attach_scan_probe(state: &mut WindowState, probe: &Arc<ScanProbe>) {
    enable_role_resolve_jobs(state);
    state.services.metadata_resolver = probe.clone();
    state.services.metadata_scan_notifier = probe.clone();
}

/// Waits until all the background jobs that were run have finished (the upper limit is the common
/// `tests::wait::until`). A job announces its completion after it leaves the registry, so by the
/// time it is empty the notifications are all in. It waits on the state, not on a fixed sleep.
pub(crate) fn wait_until_jobs_idle(state: &WindowState) {
    let jm = state.services.job_manager.as_ref().expect("JobManager");
    crate::tests::wait::until(|| jm.list_jobs().is_empty(), "the background jobs finish");
}

/// Finds no link information and touches no file (#3373).
pub(crate) struct StubLinkInfoReader;
impl crate::domain::link::LinkInfoReader for StubLinkInfoReader {
    fn read(&self, _path: &std::path::Path) -> Option<crate::domain::link::LinkInfo> {
        None
    }
    fn target_state(&self, _path: &std::path::Path) -> crate::domain::link::LinkTargetState {
        crate::domain::link::LinkTargetState::Unchecked
    }
}
