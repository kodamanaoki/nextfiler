use super::control::ControlEventHandler;
use super::file_ops::FileOpsHandler;
use super::navigation::NavigationHandler;
use super::view::ViewHandler;
use crate::application::folder_compare::{CompareCriteria, ItemDiff};
use crate::application::folder_sync::{ContentVerdict, SyncEntry, SyncMode, SyncPlan, SyncScan};
use crate::application::item_model::FileItemModel;
use crate::application::job_manager::{JobManager, ListDirectoryNotifier};
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{DriveBarOperation, ListViewOperation};

use crate::presentation::windows::window_state::{
    FolderCompareController, FolderSyncController, PendingSync, WindowState,
};
use crate::tests::mocks::{
    CallLog, CapturingListNotifier, MockDialogService, MockFactory, MockFileSystem, MockToolbar,
    PaneCapturingListNotifier,
};
use crate::tests::modal_pump::with_modal_pump;

use std::sync::{Arc, Mutex, mpsc};

mod command_sequence;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LRESULT};

struct TestSetup {
    state: WindowState,
    /// The `MockFileSystem` that is also the current FS of the pane. Used to plant the contents to
    /// be read (#643).
    fs: Arc<MockFileSystem>,
    _config_file: crate::tests::temp_files::TempConfig,
}

impl TestSetup {
    fn new() -> Self {
        Self::with_config(AppConfig::default())
    }

    /// Builds it with the config replaced (#1420). `WindowState::new` is itself the **restore** at
    /// startup, so "does the config value reach the UI state" can only be checked by going through
    /// this entry point.
    fn with_config(config: AppConfig) -> Self {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\test_dir",
            // A separate folder that is not a parent or child of `C:\test_dir`. Sync (#940) rejects
            // nested combinations at the entry point, so this is needed to build a 2-pane setup
            // without overlap.
            "C:\\other_dir",
            "C:\\test_file.txt",
        ]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let registered_folder_manager =
            Arc::new(crate::application::registered_folder_manager::RegisteredFolderManager::new());
        let factory = Box::new(MockFactory);
        let providers = vec![];
        let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
        let config_file = crate::tests::temp_files::TempConfig::new();
        let config_store = config_file.shared();

        let state = WindowState::new(
            &config,
            fs.clone(),
            fs.clone(), // shell_fs
            None,       // sharepoint_fs
            history_manager,
            registered_folder_manager,
            config_store,
            factory,
            providers,
            Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
            notifier,
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            crate::domain::google_export::ExportFormatCell::default(),
            None, // onedrive_business_fs
            None, // onedrive_personal_fs
            None, // google_drive_fs
            None, // dropbox_fs
            None, // box_fs
        );

        let mut setup = Self {
            state,
            fs,
            _config_file: config_file,
        };
        // `WindowState::new` installs the real `WindowsDialogService`. If `show_navigation_error`
        // opened a MessageBox on a navigation failure the test would never return, so replace it
        // with a mock.
        setup.state.services.dialog_service = Arc::new(MockDialogService::new());
        setup
    }

    /// Plugs in a `MockToolbar` that contains a DriveBar (#977). It pushes `drives` as items and
    /// makes `selected` the selection. Without a toolbar `ControlEventHandler` never enters the
    /// body of the DriveBar branch.
    ///
    /// The item strings are passed in the same `"C:\"` form as the production
    /// `FileSystem::list_drives()`.
    fn attach_drive_bar(&mut self, drives: &[&str], selected: usize) {
        let toolbar = MockToolbar::new();
        for drive in drives {
            toolbar.drive_bar.add_drive(drive);
        }
        toolbar.drive_bar.set_cur_sel(selected);
        self.state.ui.ui_components.toolbar = Some(Box::new(toolbar));
    }

    /// Switches to the 2-pane display and moves the opposite pane (index 1) to `other_path` (#869).
    ///
    /// `view_factory` is replaced because the default `WindowsViewFactory` cannot create a child
    /// window under a null parent window. Moving the opposite pane to a different path is a
    /// precondition of the sync tests: `set_dual_mode` creates the new pane at the same path as the
    /// active pane (left as is, "synced" could not be told apart from "was the same already").
    /// Call this before `attach_job_manager` (so that the refresh here does not mix into the
    /// enumeration requests under test).
    fn make_dual_panes(&mut self, other_path: &str) {
        use crate::presentation::windows::window_state::{
            NavigationController, PaneLifecycleController,
        };
        self.state.services.view_factory = Arc::new(crate::tests::mocks::MockViewFactory);
        PaneLifecycleController::set_dual_mode(&mut self.state, true, HWND(std::ptr::null_mut()));
        assert_eq!(self.state.ui.pane_manager.panes.len(), 2);
        NavigationController::set_path(&mut self.state, 1, VirtualPath::from_string(other_path))
            .expect("the opposite pane should be movable to another path");
        assert_ne!(
            self.state.ui.pane_manager.panes[0].get_current_path(),
            self.state.ui.pane_manager.panes[1].get_current_path(),
            "as a precondition of the sync tests the 2 panes should open different paths"
        );
    }

    /// Replaces it with an observable `MockDialogService` and returns its handle (#861).
    ///
    /// The mock that `TestSetup::new` installs is not held on to, so return values cannot be
    /// queued and arguments cannot be verified. Use this to replace it for routes where the
    /// dialog's return value changes the command's behavior.
    fn attach_dialog_service(&mut self) -> Arc<MockDialogService> {
        let service = Arc::new(MockDialogService::new());
        self.state.services.dialog_service = service.clone();
        service
    }

    /// Installs a `MockListView` in both panes and feeds each its listing (#861).
    ///
    /// At the time of `WindowState::new` the real `ViewFactory` cannot create a ListView under a
    /// null parent window, so the test explicitly prepares the views that hold the listings to be
    /// compared.
    fn attach_list_views(&mut self, active: Vec<FileItem>, other: Vec<FileItem>) {
        self.attach_list_views_filtered(active, other, None);
    }

    /// In addition to [`attach_list_views`](Self::attach_list_views), applies an instant filter
    /// (#642) to the opposite pane. Used to verify that the folder comparison uses the real items
    /// even when the other side is filtered.
    fn attach_list_views_filtered(
        &mut self,
        active: Vec<FileItem>,
        other: Vec<FileItem>,
        other_filter: Option<&str>,
    ) {
        for (index, items, filter) in [(0usize, active, None), (1usize, other, other_filter)] {
            let view = crate::tests::mocks::MockListView::new();
            let mut model = FileItemModel::new(items);
            model.set_filter(filter);
            view.set_model(Box::new(model));
            self.state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .list_view = Some(Box::new(view));
        }
    }

    /// Installs an observable `MockListView` in every pane and returns each pane's `calls` (for
    /// verifying `focus_pane` of #1404). Existing listings (including the ones `make_dual_panes`
    /// installed via `MockViewFactory`) are overwritten — the ones before the replacement do not
    /// let `calls` be inspected from outside.
    fn attach_focus_probes(&mut self) -> Vec<Arc<Mutex<Vec<String>>>> {
        self.state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .map(|pane| {
                let view = crate::tests::mocks::MockListView::new();
                let calls = view.calls.clone();
                pane.active_tab_mut().list_view = Some(Box::new(view));
                calls
            })
            .collect()
    }

    /// Installs a `JobManager` that runs enumeration jobs and returns the receiver of the submitted
    /// paths (#977).
    ///
    /// `WindowState::new` starts with `job_manager: None`, so without this `request_navigation`
    /// returns before submitting a job and the route cannot be observed.
    fn attach_job_manager(&mut self) -> mpsc::Receiver<VirtualPath> {
        self.attach_job_manager_capturing().1
    }

    /// Installs the same thing as [`attach_job_manager`](Self::attach_job_manager) and also returns
    /// where completion notifications are recorded (#643). It is needed to wait with
    /// `wait_for_completion`, rather than a fixed sleep, until the job has actually run (#1076 /
    /// #1143).
    fn attach_job_manager_capturing(
        &mut self,
    ) -> (
        Arc<crate::tests::mocks::CapturingFileOperationNotifier>,
        mpsc::Receiver<VirtualPath>,
    ) {
        let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
        let rx = self.attach_job_manager_with(notifier.clone());
        (notifier, rx)
    }

    fn attach_job_manager_with(
        &mut self,
        notifier: Arc<crate::tests::mocks::CapturingFileOperationNotifier>,
    ) -> mpsc::Receiver<VirtualPath> {
        let (tx, rx) = mpsc::channel();
        self.attach_job_manager_listing(notifier, Arc::new(CapturingListNotifier::new(tx)));
        rx
    }

    /// Observes enumeration requests **together with which pane each was submitted to** (#1393).
    ///
    /// [`attach_job_manager`](Self::attach_job_manager) passes only the path, so for a command in
    /// which both panes move at once (swap) it cannot pin down "which pane went to which path".
    /// Completion notifications arrive in no fixed order among concurrent jobs, so they are
    /// matched using `pane_index` as the key.
    fn attach_job_manager_per_pane(&mut self) -> mpsc::Receiver<(usize, VirtualPath)> {
        let (tx, rx) = mpsc::channel();
        self.attach_job_manager_listing(
            Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new()),
            Arc::new(PaneCapturingListNotifier::new(tx)),
        );
        rx
    }

    fn attach_job_manager_listing(
        &mut self,
        notifier: Arc<crate::tests::mocks::CapturingFileOperationNotifier>,
        list_notifier: Arc<dyn ListDirectoryNotifier>,
    ) {
        self.state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            notifier,
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            list_notifier,
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
        ));
    }
}

#[test]
fn test_handle_view_settings_tree_toggle() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let initial_tree_view = setup.state.ui.layout_state.show_tree_view;

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_TREE as u32);
    assert!(res.is_some());
    assert_ne!(
        setup.state.ui.layout_state.show_tree_view,
        initial_tree_view
    );

    // Toggle back
    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_TREE as u32);
    assert!(res.is_some());
    assert_eq!(
        setup.state.ui.layout_state.show_tree_view,
        initial_tree_view
    );
}

/// Hiding the tree releases the lock on the tree selection (#1898).
///
/// **Fails when**: the hide route leaves the lock in place (the "Tree locked" of the invisible tree
/// stays in the status bar, and the tree shown again does not follow the current location).
#[test]
fn hiding_the_tree_releases_tree_lock() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    setup.state.ui.layout_state.show_tree_view = true;
    setup.state.ui.tree_view_state.locked = true;

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_TREE as u32);

    assert!(res.is_some());
    assert!(!setup.state.ui.layout_state.show_tree_view);
    assert!(
        !setup.state.ui.tree_view_state.locked,
        "hiding the tree should release the lock as well"
    );
}

/// The show/hide toggles of the toolbar / status bar (#1505).
///
/// Both default to ON (`WindowConfig::default`). The test checks that one press hides and another
/// brings it back, and that **touching one does not move the other** (it catches a second toggle
/// made by copy and paste that flips the same field).
#[test]
fn the_bars_toggle_independently() {
    /// A predicate that reads one piece of state. A short name to keep the table at one case per
    /// row.
    type Read = fn(&WindowState) -> bool;

    // (command id, the field that should move, the field that must not move)
    let cases: &[(usize, Read, Read)] = &[
        (
            menu::IDM_VIEW_TOOLBAR,
            |s| s.ui.layout_state.show_toolbar,
            |s| s.ui.layout_state.show_status_bar,
        ),
        (
            menu::IDM_VIEW_STATUS_BAR,
            |s| s.ui.layout_state.show_status_bar,
            |s| s.ui.layout_state.show_toolbar,
        ),
    ];

    for &(id, target, other) in cases {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());
        assert!(target(&setup.state), "id {id}: shown by default");

        assert!(ViewHandler::handle(window, &mut setup.state, id as u32).is_some());
        assert!(!target(&setup.state), "id {id}: hidden by one press");
        assert!(other(&setup.state), "id {id}: the other does not move");

        assert!(ViewHandler::handle(window, &mut setup.state, id as u32).is_some());
        assert!(target(&setup.state), "id {id}: restored by another press");
        assert!(other(&setup.state), "id {id}: the other does not move");
    }
}

/// The height of the header band follows the toolbar's visibility (#1505).
///
/// `WindowState::header_band_height` is the only entry point shared by the 4 places that read the
/// band (the layout, the band clearing in the parent `WM_PAINT`, the Mica extension amount, and
/// `apply_header_backdrop`). Even if it forgets to pass `show_toolbar` and hard-codes `true`, the
/// unit tests on the `constants` side stay green.
#[test]
fn the_header_band_shrinks_when_the_toolbar_is_hidden() {
    use crate::presentation::constants::layout;

    let mut setup = TestSetup::new();
    let dpi = setup.state.ui.theme_state.theme.dpi;

    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, true, false),
        "the default (shown) height includes the command bar row"
    );

    setup.state.ui.layout_state.show_toolbar = false;
    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, false, false),
        "hiding it shrinks the height by the command bar row"
    );
    assert!(
        setup.state.header_band_height() < layout::header_band_height(dpi, true, false),
        "it actually gets smaller (if the two were equal the 2 above would pass vacuously)"
    );
}

/// The status bar band and the bottom margin of the toast look at the same visibility state
/// (#1505).
#[test]
fn the_status_bar_band_follows_its_visibility() {
    use crate::presentation::constants::layout;

    let mut setup = TestSetup::new();
    let dpi = setup.state.ui.theme_state.theme.dpi;

    assert_eq!(
        setup.state.status_bar_band_height(),
        layout::status_bar_band_height(dpi, true)
    );
    assert_eq!(
        setup.state.status_bar_band_height_dip(),
        layout::STATUS_BAR_HEIGHT
    );

    setup.state.ui.layout_state.show_status_bar = false;
    assert_eq!(setup.state.status_bar_band_height(), 0);
    assert_eq!(setup.state.status_bar_band_height_dip(), 0);
}

/// The tree width is restored from the config at startup (#1420).
///
/// The test goes through `WindowState::new` because this used to be a hard-coded
/// `tree_splitter_pos: 0.25`. A unit test of the clamp function alone cannot catch the mutation
/// "hard-code a fixed value again".
#[test]
fn the_tree_width_is_restored_from_the_config() {
    let mut config = AppConfig::default();
    config.window.tree_splitter_pos = Some(0.42);
    config.window.splitter_pos = Some(0.37);

    let setup = TestSetup::with_config(config);

    assert_eq!(setup.state.ui.layout_state.tree_splitter_pos, 0.42);
    assert_eq!(setup.state.ui.layout_state.pane_splitter_pos, 0.37);
}

/// When unset, it starts with the default (`LayoutState::default()`) (#1420).
#[test]
fn the_tree_width_falls_back_to_the_default_when_unset() {
    use crate::presentation::windows::window_state::layout_state::LayoutState;

    let setup = TestSetup::with_config(AppConfig::default());
    let defaults = LayoutState::default();

    assert_eq!(
        setup.state.ui.layout_state.tree_splitter_pos,
        defaults.tree_splitter_pos
    );
    assert_eq!(
        setup.state.ui.layout_state.pane_splitter_pos,
        defaults.pane_splitter_pos
    );
}

/// A hand-written out-of-range value is rounded into the same range as a drag before it is applied
/// (#1420).
///
/// The user can edit config.toml directly, so if a value such as `5.0` took effect as is, the tree
/// would fill the whole width, the listing would vanish, and the splitter could no longer be
/// grabbed.
#[test]
fn an_out_of_range_tree_width_is_clamped_on_startup() {
    use crate::presentation::constants::layout;

    let mut config = AppConfig::default();
    config.window.tree_splitter_pos = Some(5.0);
    config.window.splitter_pos = Some(-1.0);

    let setup = TestSetup::with_config(config);

    assert_eq!(
        setup.state.ui.layout_state.tree_splitter_pos,
        layout::TREE_SPLITTER_MAX
    );
    assert_eq!(
        setup.state.ui.layout_state.pane_splitter_pos,
        layout::PANE_SPLITTER_MIN
    );
}

/// The tabs restored at startup other than the active one defer their first listing (#3054), so
/// that listing is a `Settle` that restores the remembered cursor instead of a `Replace` landing on
/// `..`.
///
/// The test goes through `WindowState::new` because the fix is the call in the startup pane
/// builder: a test of the marking helper alone stays green when that call is dropped.
#[test]
fn restored_background_tabs_defer_their_first_listing_at_startup() {
    let mut config = AppConfig::default();
    config.window.left_tabs = Some(vec![
        "C:\\test_dir".to_string(),
        "C:\\other_dir".to_string(),
        "C:\\".to_string(),
    ]);
    config.window.left_active_tab_index = Some(1);

    let setup = TestSetup::with_config(config);

    let pane = &setup.state.ui.pane_manager.panes[0];
    assert_eq!(
        pane.active_tab_index(),
        1,
        "precondition: tabs[1] is active"
    );
    let marks: Vec<bool> = pane.tabs.iter().map(|t| t.deferred_settle).collect();
    assert_eq!(
        marks,
        vec![true, false, true],
        "only the restored background tabs should defer their first listing"
    );
}

/// Tabs of `WindowOpen::Tabs` built without an argument mark ("New Window" at the current
/// location, `StartupTab::unlocked`) are not a restored session, so they do not get the
/// deferred-first-listing mark (#3054). A `--new-window` argument that may name a file does
/// (`new_window_argument_tabs_defer_a_settle_that_asks_the_kind`, #3153).
#[test]
fn unmarked_window_tabs_do_not_defer_their_first_listing() {
    use crate::presentation::windows::window_state::WindowOpen;
    use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};

    let open = WindowOpen::Tabs(StartupTabs {
        tabs: vec![
            StartupTab::unlocked(VirtualPath::from_string("C:\\test_dir")),
            StartupTab::unlocked(VirtualPath::from_string("C:\\other_dir")),
        ],
        active_index: 0,
    });

    let state = window_state_opened_with(open);

    let pane = &state.ui.pane_manager.panes[0];
    assert_eq!(pane.tabs.len(), 2, "precondition: both tabs were opened");
    assert!(
        pane.tabs.iter().all(|t| !t.deferred_settle),
        "a tab handed in by --new-window should not defer its first listing"
    );
}

/// A `--new-window` argument that may name a file (`StartupTab::file_opens_parent`, #3153) defers
/// its first listing to a `Settle` that asks the FS — the active tab as well as a background one —
/// while an argument known to be a location stays unmarked.
///
/// Fails when: the mark does not reach the `Tab` (the file is listed as a folder again), the
/// active tab is left out (it is the tab the first window shows), or an unmarked tab is marked
/// (it would pay a lookup and register a SharePoint URL just by being switched to).
#[test]
fn new_window_argument_tabs_defer_a_settle_that_asks_the_kind() {
    use crate::presentation::windows::window_state::WindowOpen;
    use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};

    let open = WindowOpen::Tabs(StartupTabs {
        tabs: vec![
            StartupTab::argument(VirtualPath::from_string("C:\\test_dir\\a.txt"), true),
            StartupTab::argument(VirtualPath::from_string("C:\\other_dir"), false),
            StartupTab::argument(VirtualPath::from_string("C:\\test_dir\\b.txt"), true),
        ],
        active_index: 0,
    });

    let state = window_state_opened_with(open);

    let pane = &state.ui.pane_manager.panes[0];
    assert_eq!(
        pane.active_tab_index(),
        0,
        "precondition: tabs[0] is active"
    );
    let marks: Vec<(String, bool, bool)> = pane
        .tabs
        .iter()
        .map(|t| {
            (
                t.navigator.get_current_path().address_bar_path(),
                t.deferred_settle,
                t.file_opens_parent,
            )
        })
        .collect();
    assert_eq!(
        marks,
        vec![
            ("C:\\test_dir\\a.txt".to_string(), true, true),
            ("C:\\other_dir".to_string(), false, false),
            ("C:\\test_dir\\b.txt".to_string(), true, true),
        ],
        "only the arguments that may name a file should defer a Settle that asks the kind"
    );
}

/// A `--new-window` argument read as an archive is a place to enter (the same rule as a fixed
/// folder), so its tab drops the file mark and is not looked up (#3153).
///
/// Fails when: the mark survives the archive reading — the zip tab would pay a lookup and be
/// skipped by the synchronous listing for nothing.
#[test]
fn new_window_archive_argument_drops_the_file_mark() {
    use crate::presentation::windows::window_state::WindowOpen;
    use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};

    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    {
        let file = std::fs::File::create(&zip).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("inner.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let open = WindowOpen::Tabs(StartupTabs {
        tabs: vec![StartupTab::argument(VirtualPath::from_physical(zip), true)],
        active_index: 0,
    });

    let state = window_state_opened_with(open);

    let tab = state.ui.pane_manager.panes[0].active_tab();
    assert!(
        matches!(
            tab.navigator.get_current_path(),
            VirtualPath::Archive { .. }
        ),
        "precondition: the zip argument is read as the archive's root, got {:?}",
        tab.navigator.get_current_path()
    );
    assert!(
        !tab.file_opens_parent && !tab.deferred_settle,
        "an archive argument is a place to enter and has nothing to ask"
    );
}

/// A `--new-window` argument naming an item inside an archive (`a.zip\inner.txt`) keeps the file
/// mark after the first instance reads it as `Archive` (PR#3169 review): it may name a file, and
/// only the worker's lookup can open the archive root with it selected.
///
/// Fails when: the mark is dropped for every argument the archive reading changed — the inner
/// file is then listed as a folder in the first instance, while the second instance (whose
/// `arg_to_vpath` hands in `Archive` already) asks.
#[test]
fn new_window_argument_inside_an_archive_keeps_the_file_mark() {
    use crate::presentation::windows::window_state::WindowOpen;
    use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};

    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    {
        let file = std::fs::File::create(&zip).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("inner.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let open = WindowOpen::Tabs(StartupTabs {
        tabs: vec![StartupTab::argument(
            VirtualPath::from_physical(zip.join("inner.txt")),
            true,
        )],
        active_index: 0,
    });

    let state = window_state_opened_with(open);

    let tab = state.ui.pane_manager.panes[0].active_tab();
    assert!(
        matches!(
            tab.navigator.get_current_path(),
            VirtualPath::Archive { internal_path, .. } if !internal_path.as_os_str().is_empty()
        ),
        "precondition: the argument is read as a path inside the archive, got {:?}",
        tab.navigator.get_current_path()
    );
    assert!(
        tab.file_opens_parent && tab.deferred_settle,
        "an item inside an archive may name a file and must still be asked"
    );
}

/// Builds a `WindowState` the way a new window is built, opening `open` in the left pane.
fn window_state_opened_with(
    open: crate::presentation::windows::window_state::WindowOpen,
) -> WindowState {
    use crate::application::job_manager as jm;
    use crate::presentation::windows::window_state::WindowNotifiers;

    let setup = TestSetup::new();
    let shared = setup
        .state
        .services
        .shared
        .clone()
        .expect("WindowState::new installs the shared services");
    let notifiers = WindowNotifiers {
        file_operation: Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new()),
        list_directory: Arc::new(jm::NoopListDirectoryNotifier),
        tree_expansion: Arc::new(jm::NoopTreeExpansionNotifier),
        role_resolved: Arc::new(jm::NoopRoleResolvedNotifier),
        sort_done: Arc::new(jm::NoopSortDoneNotifier),
        preview_ready: Arc::new(jm::NoopPreviewReadyNotifier),
        shortcut_resolved: Arc::new(jm::NoopShortcutResolvedNotifier),
        duplicate_name_resolved: Arc::new(jm::NoopDuplicateNameResolvedNotifier),
        folder_size: Arc::new(jm::NoopFolderSizeNotifier),
        metadata_scan: Arc::new(jm::NoopMetadataScanNotifier),
        info_metadata: Arc::new(jm::NoopInfoMetadataNotifier),
        info_links: Arc::new(jm::NoopInfoLinksNotifier),
    };
    WindowState::with_shared(&AppConfig::default(), shared, notifiers, open)
}

/// "New Window" (#798) does not build the window but ends by posting `AppMessage::OpenWindow`.
/// In a test where the HWND it posts to is null, it finishes right here — if it went back to
/// calling `CreateWindowExW` while holding `&mut WindowState` (the `WM_CREATE` of the new window
/// delivers a message to this window synchronously), this test would still pass but a hole of the
/// `tests/modal_dialog_borrow_test.rs` family would open.
#[test]
fn new_window_is_dispatched_to_its_handler() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_NEW_WINDOW as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    // It ends with the post, so the pane layout of this window does not change.
    assert_eq!(setup.state.ui.pane_manager.panes.len(), 1);
}

#[test]
fn test_handle_navigation_exit() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXIT as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

#[test]
fn test_handle_view_settings_refresh() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_REFRESH as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

#[test]
fn test_handle_navigation_open_directory_basic() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_OPEN as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

/// A DriveBar selection (`CBN_SELCHANGE`) reaches the active pane as navigation to the root of the
/// selected drive. The wiring of `get_selected_drive()` → `VirtualPath::from_string` →
/// `navigate_to_path` is observed through the path of the submitted enumeration request.
///
/// By choosing a **drive different from** the current one (`C:\`), the test tells "the selected
/// value flowed through" apart from "the current folder was merely re-enumerated".
///
/// #977: previously `TestSetup` had no toolbar and the branch in `control.rs` short-circuited at
/// the first `let Some(tb)`, so the test looked only at the unconditional
/// `return Some(LRESULT(0))` and was always green.
#[test]
fn drive_bar_selection_navigates_active_pane_to_selected_drive() {
    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    setup.attach_drive_bar(&["C:\\", "D:\\"], 1);
    let window = HWND(std::ptr::null_mut());

    // ID_DRIVEBAR (2) with CBN_SELCHANGE
    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::DRIVE_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert_eq!(
        res,
        Some(LRESULT(0)),
        "a notification addressed to the DriveBar should be consumed here"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index();
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "an enumeration job should be attached to the active tab"
    );

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the selected drive should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string("D:\\"),
        "should navigate to the root of the selected drive"
    );
}

/// Even when addressed to the DriveBar, a notification other than `CBN_SELCHANGE` does not
/// navigate; the notification is only swallowed. This pins down the `code` check in `control.rs`
/// (no re-enumeration on every focus move).
#[test]
fn drive_bar_non_selchange_notification_does_not_navigate() {
    let mut setup = TestSetup::new();
    let _requested_paths = setup.attach_job_manager();
    setup.attach_drive_bar(&["C:\\", "D:\\"], 1);
    let window = HWND(std::ptr::null_mut());

    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::DRIVE_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SETFOCUS,
    );
    assert_eq!(
        res,
        Some(LRESULT(0)),
        "a notification addressed to the DriveBar should be consumed here"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index();
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "no enumeration job should be submitted for anything other than CBN_SELCHANGE"
    );
}

/// The 2 commands `Ctrl+←` / `Ctrl+→` (#1491) navigate the active pane to the previous / next
/// drive root. The wiring from the `WM_COMMAND` id through `list_drives()` → cycling →
/// `navigate_to_path` is observed through the path of the submitted enumeration request (the
/// pattern of #977).
///
/// The list has 3 drives so the test can see "next" and "previous" go to **different drives**. With
/// 2 drives, previous and next would be the same drive, and a mutation that mixes up the direction
/// (ignoring `forward`) would stay green.
#[test]
fn drive_cycling_commands_navigate_the_active_pane_to_the_neighbouring_drive() {
    use crate::presentation::windows::window_state::NavigationController;

    for (id, expected) in [
        (menu::IDM_NAV_NEXT_DRIVE, "D:\\"),
        (menu::IDM_NAV_PREV_DRIVE, "E:\\"),
    ] {
        let mut setup = TestSetup::new();
        *setup.fs.drives.lock().unwrap() = ["C:\\", "D:\\", "E:\\"].map(String::from).to_vec();
        NavigationController::set_path(
            &mut setup.state,
            0,
            VirtualPath::from_string("C:\\test_dir"),
        )
        .expect("the active pane should be movable under C:");
        let requested_paths = setup.attach_job_manager();
        let window = HWND(std::ptr::null_mut());

        let res = NavigationHandler::handle(window, &mut setup.state, id as u32);
        assert_eq!(res, Some(LRESULT(0)), "id={id} should be consumed here");
        // The destination is decided on a worker and posted back (#3046); with no window the
        // post cannot arrive, so the request in flight is resolved here in its place.
        NavigationController::run_pending_drive_cycle(&mut setup.state, window);

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the cycle target should be submitted");
        assert_eq!(
            requested,
            VirtualPath::from_string(expected),
            "id={id} went to the wrong destination"
        );
    }
}

/// When the drive cannot be determined from the current location, the starting point of the cycle
/// is **the drive selected in the drive bar** (PR#1639 review finding).
///
/// `select_drive_from_path` does not change the selection for a non-disk path, so after looking at
/// `E:` and then moving to the cloud the highlight stays on `E:`. Falling back to `C:` here would
/// disagree with the screen.
///
/// By placing the pane on a drive that is **not in** the list (`C:`), the test reaches the same
/// branch without using a pseudo path that `MockFileSystem` cannot enumerate. `C:` is not in the
/// list, so the `C:` fallback is also a no-op, and without looking at the bar's selection the
/// result would be the drive after the first (`D:`), i.e. `E:`.
#[test]
fn drive_cycling_uses_the_drive_bar_selection_when_the_current_drive_is_unknown() {
    use crate::presentation::windows::window_state::NavigationController;

    let mut setup = TestSetup::new();
    *setup.fs.drives.lock().unwrap() = ["D:\\", "E:\\", "F:\\"].map(String::from).to_vec();
    NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("the active pane should be movable to a drive not in the list");
    setup.attach_drive_bar(&["D:\\", "E:\\", "F:\\"], 1); // the highlight is on E:
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_NEXT_DRIVE as u32);
    assert_eq!(res, Some(LRESULT(0)));
    // Resolved in place of the worker, whose post cannot arrive without a window (#3046).
    NavigationController::run_pending_drive_cycle(&mut setup.state, window);

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the cycle target should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string("F:\\"),
        "should go to the one after the highlighted E: (without the bar it is the E: after D:)"
    );
}

#[test]
fn test_handle_control_events_address_bar() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // ID_ADDRESSBAR (1) with CBN_SELCHANGE
    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::ADDRESS_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

/// Even if a COMBOBOX selection notification arrives during mark mode, it must not trigger
/// history navigation (#1487).
///
/// In mark mode `F4` / `↑` / `↓` are swallowed (`FilterInputKeyHandler`), so the dropdown normally
/// does not open, but the dropdown button can be pressed with the mouse and **the band still has
/// the history loaded**.
///
/// The history navigation side is written in the **permitting form**: "only in edit mode and
/// breadcrumb mode". If the exclusions were lined up as `!filter_mode && !command_mode && …`, then
/// when a mode is added, the dropdown of a new mode that was forgotten would become a band that
/// "moves somewhere when you choose".
#[test]
fn mark_mode_swallows_the_dropdown_selection_instead_of_navigating() {
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::tests::mocks::MockAddressBar;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let address_bar = MockAddressBar::new();
    setup.state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
    // Prepare a target that would really be moved to if the suppression came off (without one,
    // "does not move" cannot be measured).
    address_bar.select_history(r"C:\other_dir");

    OmnibarController::activate_mark(&mut setup.state, window);
    assert_eq!(setup.state.ui.ui_components.omnibar_mode, OmnibarMode::Mark);

    ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::ADDRESS_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );

    // What is checked is **not the return value but what did not happen**. The gatekeeper is
    // written so that it does not enter "the branch that causes navigation", and the notification
    // itself passes through, as in filter / search mode.
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "choosing a history entry must not navigate"
    );
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Mark,
        "the mode does not change either"
    );

    // Control: in edit mode the same notification really navigates (i.e. the assert above is not a
    // no-op).
    OmnibarController::deactivate_mark(&mut setup.state, window);
    OmnibarController::activate_edit(&mut setup.state, window);
    setup.attach_job_manager();
    ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::ADDRESS_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "in edit mode choosing a history entry navigates"
    );
}

/// With `O` ([`menu::IDM_PANE_SYNC_TO_OTHER`]) the opposite pane navigates to the active pane's
/// path and the active pane itself does not move (#869).
#[test]
fn pane_sync_to_other_navigates_the_other_pane_to_the_active_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());
    let active_path = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();

    let res = NavigationHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_PANE_SYNC_TO_OTHER as u32,
    );
    assert_eq!(res, Some(LRESULT(0)));

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the opposite pane should be submitted");
    assert_eq!(
        requested, active_path,
        "the opposite pane should navigate to the same path as the active pane"
    );
    assert!(
        setup.state.ui.pane_manager.panes[1]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "an enumeration job should be attached to the active tab of the opposite pane"
    );
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "the active pane, the sync source, should not move"
    );
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "sync should not change the active pane"
    );
}

/// `Ctrl+O` (moved from `Shift+O` in #2585; [`menu::IDM_PANE_SYNC_FROM_OTHER`]) is the reverse
/// direction: the active pane navigates to the opposite pane's path (#869). This pins down that it
/// is not mixed up with `O`.
#[test]
fn pane_sync_from_other_navigates_the_active_pane_to_the_other_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());
    let other_path = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();

    let res = NavigationHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_PANE_SYNC_FROM_OTHER as u32,
    );
    assert_eq!(res, Some(LRESULT(0)));

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the active pane should be submitted");
    assert_eq!(
        requested, other_path,
        "the active pane should navigate to the same path as the opposite pane"
    );
    assert!(
        setup.state.ui.pane_manager.panes[1]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "the opposite pane, the sync source, should not move"
    );
}

/// With 2 panes that already have the same path open, syncing does not submit an enumeration
/// (#869). This pins down the short circuit that avoids stacking history for the same path.
#[test]
fn pane_sync_does_nothing_when_both_panes_are_already_on_the_same_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    // Move the active pane to the same path as the opposite pane (the initial path `C:\` has no
    // real entity in `MockFileSystem` and cannot be enumerated, so align both panes on the existing
    // `C:\test_dir`).
    let other_path = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();
    crate::presentation::windows::window_state::NavigationController::set_path(
        &mut setup.state,
        0,
        other_path,
    )
    .expect("the active pane should be movable to the same path as the opposite pane");
    assert_eq!(
        setup.state.ui.pane_manager.panes[0].get_current_path(),
        setup.state.ui.pane_manager.panes[1].get_current_path(),
    );
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_PANE_SYNC_TO_OTHER as u32,
    );
    assert_eq!(res, Some(LRESULT(0)));
    assert!(
        setup.state.ui.pane_manager.panes[1]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "no enumeration should be submitted for the same path"
    );
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no enumeration request should be sent for the same path"
    );
}

/// With [`menu::IDM_PANE_SWAP`] the 2 panes navigate **to each other's paths** (#1393).
///
/// This is the only difference from "match" (#869), so to catch implementations where only one side
/// moves or both end up at the same path, which pane went to which path is matched using
/// `pane_index`.
#[test]
fn pane_swap_navigates_each_pane_to_the_other_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let active_path = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();
    let other_path = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();
    let requested = setup.attach_job_manager_per_pane();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_SWAP as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");

    // The 2 enumeration jobs run concurrently, so the arrival order is not fixed. Collect them
    // keyed by pane number.
    let mut requested_by_pane = std::collections::HashMap::new();
    for _ in 0..2 {
        let (pane_index, path) = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("enumeration requests should be submitted to both panes");
        assert!(
            requested_by_pane.insert(pane_index, path).is_none(),
            "submitted twice to the same pane (the other one did not move)"
        );
    }
    assert_eq!(
        requested_by_pane.get(&0),
        Some(&other_path),
        "the active pane should move to the opposite pane's path"
    );
    assert_eq!(
        requested_by_pane.get(&1),
        Some(&active_path),
        "the opposite pane should move to the active pane's path"
    );
    for index in [0, 1] {
        assert!(
            setup.state.ui.pane_manager.panes[index]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "an enumeration job should be attached to the active tab of pane {index}"
        );
    }
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "swapping should not change the active pane"
    );
}

/// With 2 panes that already have the same path open, swapping does not submit an enumeration
/// (#1393). This pins down the short circuit that prevents only the history of both panes from
/// growing although nothing looks different.
#[test]
fn pane_swap_does_nothing_when_both_panes_are_already_on_the_same_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let other_path = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();
    crate::presentation::windows::window_state::NavigationController::set_path(
        &mut setup.state,
        0,
        other_path,
    )
    .expect("the active pane should be movable to the same path as the opposite pane");
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_SWAP as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no enumeration request should be sent for the same path"
    );
}

/// [`menu::IDM_PANE_FOCUS_OTHER`] activates the opposite pane and `set_focus` reaches its content
/// view (#1404). It round-trips, so the test also checks that it reaches the original pane when
/// returning.
#[test]
fn focus_other_pane_activates_and_focuses_the_other_pane() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 0);

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert!(
        calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
        "set_focus did not reach the listing of pane 1"
    );
    assert!(
        !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "set_focus must not reach the listing of pane 0"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "running it again should return to the original pane (round trip)"
    );
    assert!(
        calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "set_focus did not reach the listing of pane 0 after returning"
    );
}

/// In the single-pane display [`menu::IDM_PANE_FOCUS_OTHER`] does nothing but show a warning toast
/// (#1404). The same default as `sync-to-other` / `swap-panes` (when in doubt, not "enable it" but
/// the side where the layout must not change in a single pane).
#[test]
fn focus_other_pane_in_single_pane_keeps_the_active_pane() {
    let mut setup = TestSetup::new();
    let calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "the active pane should not move in a single pane"
    );
    assert!(
        !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "set_focus must not arrive in a single pane"
    );
}

/// Even if [`menu::IDM_PANE_FOCUS_OTHER`] is pressed during the input mode of the instant filter,
/// the filter is carried over **still bound to the original pane**, and a later `Esc` clears the
/// original pane (#2216).
///
/// PR #2214 blocked this by folding the mode at the entry of `F6` (without folding, the
/// `deactivate` of that time applied `set_filter(None)` to the listing of the **new active pane**,
/// and the original pane stayed filtered with nothing shown in the band). Since #2216 the clearing
/// target is the origin listing, so `F6` no longer folds and lets the use case "operate the
/// opposite side while looking at the filtered listing" through. The test pins this down by two
/// facts: right after the move no `set_filter(None)` goes to either listing, and the later
/// clearing reaches only the original pane (0).
#[test]
fn focus_other_pane_keeps_the_filter_bound_to_the_origin_pane() {
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::windows::window_state::OmnibarController;

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    OmnibarController::activate(&mut setup.state, window);
    pane0_list_view(&setup).set_filter(Some("a"));
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Filter,
        "precondition: filter input mode"
    );
    // Exclude the precondition's `set_filter(Some)` from the observation.
    calls[0].lock().unwrap().clear();

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Filter,
        "the filter should remain bound to the original pane"
    );
    for (i, pane_calls) in calls.iter().enumerate() {
        assert!(
            !pane_calls
                .lock()
                .unwrap()
                .iter()
                .any(|s| s == "set_filter(None)"),
            "no filter clearing must reach the listing of pane {i} at the time of the move: {:?}",
            pane_calls.lock().unwrap()
        );
    }
    assert!(
        pane0_list_view(&setup).filter_active(),
        "the filter of the original pane (0) should remain"
    );

    // Clearing (`Esc`) while on the opposite side reaches the origin, i.e. the original pane.
    OmnibarController::deactivate(&mut setup.state, window);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Breadcrumb
    );
    assert!(
        calls[0]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_filter(None)"),
        "the filter clearing should reach the listing of the original pane (0): {:?}",
        calls[0].lock().unwrap()
    );
    assert!(
        !calls[1]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_filter(None)"),
        "the filter clearing must not reach the listing of the destination pane (1)"
    );
}

/// Pressing [`menu::IDM_PANE_FOCUS_OTHER`] during the input mode of the tab list (#1392) folds the
/// mode and then moves. Modes not bound to a pane (Command / Tabs) should be classified on the
/// "fold" side by `dismiss_pane_unbound_modes`; if one is missed, only the active pane moves while
/// the dropdown of tab candidates stays in the band (unlike the filter, there is no point in
/// carrying it over bound to the origin listing).
#[test]
fn focus_other_pane_dismisses_the_tab_list_mode_first() {
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::windows::window_state::OmnibarController;

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let _calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    OmnibarController::activate_tabs(&mut setup.state, window);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Tabs,
        "precondition: tab list mode"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Breadcrumb,
        "the tab list mode should be folded before moving"
    );
    assert!(
        setup.state.ui.ui_components.omnibar_tab_results.is_empty(),
        "folding also discards the candidate list"
    );
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
}

/// Go to place (#1425): [`menu::IDM_NAV_GO_TO_PLACE`] opens `Go` mode, and the bookmarks come first
/// among the candidates. When the matching word narrows to that row and it is confirmed, the mode
/// is folded and then the active pane moves to that place. The candidate list and the COMBOBOX
/// rows have the same count.
#[test]
fn go_to_place_lists_registered_folders_and_navigates_to_the_chosen_row() {
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::tests::mocks::MockAddressBar;

    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    let address_bar = MockAddressBar::new();
    setup.state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
    setup
        .state
        .services
        .registered_folder_manager
        .add_with_label(r"C:\go_target".to_string(), Some("GoTarget".to_string()));
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_GO_TO_PLACE as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.ui_components.omnibar_mode, OmnibarMode::Go);
    let items = address_bar.items();
    assert_eq!(
        items.len(),
        setup.state.ui.ui_components.omnibar_go_results.len(),
        "the list of run targets and the COMBOBOX row count should match"
    );
    assert!(
        items.first().is_some_and(|i| i.contains("GoTarget")),
        "the first is a bookmark row: {items:?}"
    );

    address_bar.set_path("gotarget");
    OmnibarController::on_go_query_changed(&mut setup.state);
    assert_eq!(
        address_bar.items().len(),
        1,
        "narrowed to 1 row by the matching word"
    );

    OmnibarController::execute_selected_go(&mut setup.state, window);

    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Breadcrumb,
        "folds on confirmation"
    );
    assert!(setup.state.ui.ui_components.omnibar_go_rows.is_empty());
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the chosen place should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string(r"C:\go_target"),
        "should move to the location of the bookmark"
    );
}

/// Narrows a Go to place (#1425) row to 1 row with the matching word and then confirms it. Also
/// checks that the narrowed result is 1 row, and returns the label of that row (read before
/// confirming).
fn open_go_and_execute_only_row(setup: &mut TestSetup, query: &str) -> String {
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::tests::mocks::MockAddressBar;

    let address_bar = MockAddressBar::new();
    setup.state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
    let window = HWND(std::ptr::null_mut());
    NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_GO_TO_PLACE as u32);
    address_bar.set_path(query);
    OmnibarController::on_go_query_changed(&mut setup.state);
    let items = address_bar.items();
    assert_eq!(
        items.len(),
        1,
        "precondition: '{query}' narrows to 1 row: {items:?}"
    );
    OmnibarController::execute_selected_go(&mut setup.state, window);
    items[0].clone()
}

/// A drive row enters by the entry rule of #1350, and the location shown alongside the row matches
/// the actual destination: if you are on another drive it goes to the remembered location, and if
/// remembering is disabled it goes to the root (in both cases the alongside text follows).
#[test]
fn go_to_place_drive_row_shows_and_enters_the_same_place() {
    for (remember, expected) in [(true, r"E:\photos"), (false, r"E:\")] {
        let mut config = AppConfig::default();
        config.navigation = Some(crate::domain::config::NavigationConfig {
            remember_drive_dirs: Some(remember),
            ..Default::default()
        });
        let mut setup = TestSetup::with_config(config.clone());
        if let Some(repo) = &setup.state.services.config_repository {
            repo.save(&config).unwrap();
        }
        *setup.fs.drives.lock().unwrap() = vec!["C:\\".to_string(), "E:\\".to_string()];
        setup
            .state
            .services
            .history_manager
            .record_drive_dir('E', r"E:\photos".to_string())
            .unwrap();
        let requested_paths = setup.attach_job_manager();

        let label = open_go_and_execute_only_row(&mut setup, "E:");

        assert_eq!(
            label.contains("photos"),
            remember,
            "remember={remember}: the alongside text should follow the destination: {label}"
        );
        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the drive should be submitted");
        assert_eq!(
            requested,
            VirtualPath::from_string(expected),
            "remember={remember}"
        );
    }
}

/// The root of a pinned drive enters the remembered location, the same as opening it from the
/// pins on Home (#1350).
#[test]
fn go_to_place_pinned_drive_root_enters_the_remembered_folder() {
    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let pinned =
        std::sync::Arc::new(crate::application::pinned_folder_manager::PinnedFolderManager::new());
    pinned.load_state(&[r"E:\".to_string()]);
    setup
        .state
        .services
        .cloud_fs
        .set_pinned_folder_manager(pinned);
    setup
        .state
        .services
        .history_manager
        .record_drive_dir('E', r"E:\photos".to_string())
        .unwrap();
    let requested_paths = setup.attach_job_manager();

    let label = open_go_and_execute_only_row(&mut setup, "E:");

    assert!(
        label.starts_with(&crate::fl!("omnibar-go-group-pinned")),
        "precondition: the pin row is hit (the only mock drive is C:): {label}"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request should be submitted");
    assert_eq!(requested, VirtualPath::from_string(r"E:\photos"));
}

/// [`menu::IDM_PANE_FOCUS_LEFT`] / [`menu::IDM_PANE_FOCUS_RIGHT`] are absolute (#1404). RIGHT does
/// nothing but show a warning toast in the single-pane display, but **LEFT runs even in a single
/// pane because pane 0 always exists** — the test checks that it does not stop at the toast and
/// reaches `set_focus`.
#[test]
fn focus_left_and_right_pane_are_absolute() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    setup.state.ui.pane_manager.set_active_pane_index(1);

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_LEFT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 0);
    assert!(
        calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "LEFT should deliver set_focus to pane 0"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_RIGHT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert!(
        calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
        "RIGHT should deliver set_focus to pane 1"
    );

    // Single-pane display: RIGHT has no pane 1, so it does nothing but show a warning toast.
    let mut single = TestSetup::new();
    let single_calls = single.attach_focus_probes();

    let res =
        NavigationHandler::handle(window, &mut single.state, menu::IDM_PANE_FOCUS_RIGHT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        single.state.ui.pane_manager.active_pane_index(),
        0,
        "RIGHT in a single pane should not move the active pane"
    );
    assert!(
        !single_calls[0]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_focus"),
        "set_focus must not arrive on RIGHT in a single pane"
    );

    // Single-pane display: LEFT always has pane 0, so it runs instead of showing a toast.
    let res =
        NavigationHandler::handle(window, &mut single.state, menu::IDM_PANE_FOCUS_LEFT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(single.state.ui.pane_manager.active_pane_index(), 0);
    assert!(
        single_calls[0]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_focus"),
        "LEFT should deliver set_focus to pane 0 even in a single pane"
    );
}

/// Stacks 2 steps of history and then returns the active pane to `C:\test_dir` (the test
/// precondition of #900).
///
/// The initial path `C:\` has no real entity in `MockFileSystem` and cannot be enumerated, so it
/// cannot be used as the origin of the history. Stack it by going through 2 folders that exist.
fn setup_with_history() -> TestSetup {
    use crate::presentation::windows::window_state::NavigationController;

    let mut setup = TestSetup::new();
    for path in ["C:\\test_dir", "C:\\other_dir"] {
        NavigationController::set_path(&mut setup.state, 0, VirtualPath::from_string(path))
            .expect("the history should be stackable");
    }
    setup
}

/// With the mouse back button ([`menu::IDM_NAV_BACK`]) the active pane navigates to the previous
/// history entry (#900). The wiring is observed through the path of the submitted enumeration
/// request.
#[test]
fn nav_back_navigates_the_active_pane_to_the_previous_history_entry() {
    let mut setup = setup_with_history();
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_BACK as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the previous history entry should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string("C:\\test_dir"),
        "should go back to the previous history entry"
    );
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "an enumeration job should be attached to the active tab"
    );
}

/// The mouse forward button ([`menu::IDM_NAV_FORWARD`]) goes in the reverse direction (#900). This
/// pins down that it is not mixed up with back.
#[test]
fn nav_forward_navigates_the_active_pane_to_the_next_history_entry() {
    let mut setup = setup_with_history();
    // Create the forward target. The synchronous `go_back` commits the index only when the
    // enumeration succeeds, so going back to the existing `C:\test_dir` commits the history
    // position one step back.
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .go_back()
        .expect("it should be possible to go back to a folder that exists");
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .can_go_forward(),
        "right after going back there should be a forward target"
    );

    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_FORWARD as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the next history entry should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string("C:\\other_dir"),
        "should go forward to the next history entry"
    );
}

/// Running "forward" with no forward target does not crash but falls back to re-enumerating the
/// current path (#900). This pins down the `peek_forward == None` branch of
/// `prepare_go_forward`.
#[test]
fn nav_forward_without_history_falls_back_to_refreshing_the_current_path() {
    let mut setup = setup_with_history();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();
    assert!(
        !setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .can_go_forward(),
        "at the end of the history there should be no forward target"
    );

    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_FORWARD as u32);
    assert_eq!(res, Some(LRESULT(0)));

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("a re-enumeration request should be submitted");
    assert_eq!(
        requested, current,
        "should stay at re-enumerating the current path"
    );
}

/// The history list popup (#1389) is dispatched here. It is actually opened only after the popup
/// is posted (#1725), and in a test where the HWND it posts to is null it finishes here — the same
/// form as the tests of the other posting commands (the ones going through
/// [`AppMessage::ShowPopupMenu`](crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu)).
#[test]
fn nav_history_list_is_dispatched_to_its_handler() {
    let mut setup = setup_with_history();
    let window = HWND(std::ptr::null_mut());

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_HISTORY_LIST as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
}

/// In the single-pane display there is no opposite pane, so the command is consumed but does not
/// navigate (sync is #869, swap is #1393). Both only notify with a toast and do nothing else.
#[test]
fn pane_sync_and_swap_do_nothing_in_single_pane_view() {
    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());
    assert_eq!(setup.state.ui.pane_manager.panes.len(), 1);

    for id in [
        menu::IDM_PANE_SYNC_TO_OTHER,
        menu::IDM_PANE_SYNC_FROM_OTHER,
        menu::IDM_PANE_SWAP,
    ] {
        let res = NavigationHandler::handle(window, &mut setup.state, id as u32);
        assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    }

    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "no enumeration should be submitted in a single pane"
    );
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no enumeration request should be sent in a single pane"
    );
}

// ---- Folder comparison mark (#861) ----
//
// The comparison itself is covered by the unit tests of `folder_compare`, and its reflection in the
// check set by those of `ItemListController`. Here we check that the real route "command id →
// index the opposite pane's listing → dialog → mark on the active pane" is connected (that the
// direction of the comparison is not mixed up).

/// A helper that assumes the items are lined up in the order passed to the model, because the
/// display order is decided by the helper itself.
fn compare_item(name: &str, size: u64, mtime_secs: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        std::path::PathBuf::from(name),
        FileType::File,
        size,
        Some(std::time::UNIX_EPOCH + Duration::from_secs(mtime_secs)),
        0,
    )
}

fn parent_dir_item() -> FileItem {
    FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from(".."),
        FileType::ParentDir,
        0,
        None,
        0,
    )
}

/// Active pane: 0=`..` / 1=only.txt (not in the opposite pane) / 2=new.txt (newer than in the
/// opposite pane) / 3=same.txt (identical). The opposite pane has new.txt (older) and same.txt.
fn setup_compare_panes() -> (TestSetup, Arc<MockDialogService>) {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(
        vec![
            parent_dir_item(),
            compare_item("only.txt", 10, 100),
            compare_item("new.txt", 10, 300),
            compare_item("same.txt", 10, 100),
        ],
        vec![
            parent_dir_item(),
            compare_item("new.txt", 10, 100),
            compare_item("same.txt", 10, 100),
        ],
    );
    (setup, dialogs)
}

/// Whether display-order `index` of the active pane's `list_view` is checked.
fn is_checked(setup: &TestSetup, pane: usize, index: i32) -> bool {
    setup.state.ui.pane_manager.panes[pane]
        .active_tab()
        .list_view
        .as_ref()
        .expect("a view should be installed")
        .is_selected(index)
}

#[test]
fn compare_mark_checks_items_missing_or_newer_than_the_other_pane() {
    let (mut setup, dialogs) = setup_compare_panes();
    dialogs.push_compare_result(Some(CompareCriteria::default()));

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert_eq!(res, Some(LRESULT(0)));

    assert!(!is_checked(&setup, 0, 0), "`..` should not be marked");
    assert!(
        is_checked(&setup, 0, 1),
        "an item not in the opposite pane should be marked"
    );
    assert!(
        is_checked(&setup, 0, 2),
        "an item newer than in the opposite pane should be marked"
    );
    assert!(
        !is_checked(&setup, 0, 3),
        "an identical item should not be marked"
    );
    // The comparison partner is the opposite pane. Pin down the direction by the path passed to
    // the dialog.
    assert_eq!(
        dialogs.compare_other_path.lock().unwrap().as_deref(),
        Some(
            setup.state.ui.pane_manager.panes[1]
                .get_current_path()
                .address_bar_path()
                .as_str()
        )
    );
    // The marks on the opposite pane are not touched.
    assert!(!is_checked(&setup, 1, 1));
}

#[test]
fn compare_mark_sees_rows_hidden_by_the_other_panes_filter() {
    // Even while the opposite pane is filtered, the comparison partner is "the items that really
    // exist". Marking a same.txt that is merely hidden as "not in the opposite pane" would go
    // straight on to a diff copy and cause an overwrite accident.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views_filtered(
        vec![parent_dir_item(), compare_item("same.txt", 10, 100)],
        vec![
            parent_dir_item(),
            compare_item("same.txt", 10, 100),
            compare_item("photo.jpg", 10, 100),
        ],
        Some("*.jpg"),
    );
    dialogs.push_compare_result(Some(CompareCriteria::default()));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert!(
        !is_checked(&setup, 0, 1),
        "an item of the same name that is merely hidden by the opposite pane's filter must not be treated as missing"
    );
}

#[test]
fn compare_mark_does_nothing_when_the_dialog_is_cancelled() {
    let (mut setup, dialogs) = setup_compare_panes();
    dialogs.push_compare_result(None);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert_eq!(res, Some(LRESULT(0)));
    for index in 0..4 {
        assert!(
            !is_checked(&setup, 0, index),
            "nothing should be marked on cancel"
        );
    }
}

#[test]
fn compare_mark_remembers_the_last_criteria_for_the_next_run() {
    // The chosen condition is remembered as the initial value of the next dialog (for the use case
    // of looking through other folders with the same condition).
    let (mut setup, dialogs) = setup_compare_panes();
    let chosen = CompareCriteria {
        missing: false,
        newer: false,
        size_differs: true,
        exists: false,
        same_name_size: false,
        content_equal: false,
    };
    dialogs.push_compare_result(Some(chosen));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert_eq!(setup.state.ui.ui_components.compare_criteria, Some(chosen));
}

#[test]
fn compare_mark_is_inert_in_single_pane_view() {
    // In a single pane there is no comparison partner. The command is only consumed, without even
    // showing the dialog.
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    assert_eq!(setup.state.ui.pane_manager.panes.len(), 1);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert!(
        dialogs.compare_other_path.lock().unwrap().is_none(),
        "the condition dialog should not be shown in a single pane"
    );
}

/// If either the own pane or the opposite pane is a synthetic view (search results, tag
/// aggregation), the condition dialog is refused without being shown (#2283). The comparison looks
/// up the partner by name, so in a synthetic view files of the same name in different folders are
/// matched against the same single item of the opposite pane. The control is
/// `compare_mark_checks_items_missing_or_newer_than_the_other_pane` (with the same listing, an
/// ordinary folder is marked).
#[test]
fn compare_mark_refuses_a_synthetic_view_on_either_side() {
    use crate::domain::virtual_path::SearchQuery;

    let search = VirtualPath::Search {
        base: Box::new(VirtualPath::from_string("C:\\test_dir")),
        query: Box::new(SearchQuery::new("txt")),
    };
    let tag = VirtualPath::TagQuery {
        id: "red".to_string(),
    };
    // (the opposite pane is search results) / (the own pane is tag aggregation)
    for (pane, path) in [(1usize, search), (0usize, tag)] {
        let (mut setup, dialogs) = setup_compare_panes();
        dialogs.push_compare_result(Some(CompareCriteria::default()));
        setup.state.ui.pane_manager.panes[pane]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(path.clone());

        let res = with_modal_pump(&mut setup.state, |s, w| {
            FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
        });
        assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
        assert!(
            dialogs.compare_other_path.lock().unwrap().is_none(),
            "the condition dialog should not be shown when {path:?} is in pane {pane}"
        );
        for index in 0..4 {
            assert!(
                !is_checked(&setup, 0, index),
                "nothing should be marked when {path:?} is in pane {pane}"
            );
        }
    }
}

/// Wherever a section heading (`pinned://` / `drives://`) is on either side, the condition dialog
/// is refused without being shown (#2289). What is lined up are folders in separate locations, and
/// there is no point in matching their names against the names of real folders. The check is the
/// same `is_non_folder_listing` as the folder sync. The control is
/// `compare_mark_checks_items_missing_or_newer_than_the_other_pane`.
#[test]
fn compare_mark_refuses_a_section_listing_on_either_side() {
    for section in [
        crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
    ] {
        for pane in [0usize, 1usize] {
            let (mut setup, dialogs) = setup_compare_panes();
            dialogs.push_compare_result(Some(CompareCriteria::default()));
            setup.state.ui.pane_manager.panes[pane]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_string(section));

            let res = with_modal_pump(&mut setup.state, |s, w| {
                FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
            });
            assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
            assert!(
                dialogs.compare_other_path.lock().unwrap().is_none(),
                "the condition dialog should not be shown when {section} is in pane {pane}"
            );
            for index in 0..4 {
                assert!(
                    !is_checked(&setup, 0, index),
                    "nothing should be marked when {section} is in pane {pane}"
                );
            }
        }
    }
}

/// Wherever a Shell namespace that is not a file system (This PC, Control Panel) is on either side,
/// the condition dialog is refused without being shown (#2298). What is lined up are drives and
/// applets, and there is no point in matching their names against the names of real folders. A
/// Shell location that resolves to a real folder (`shell:SendTo`) has its accepting side bound by
/// the predicate test (`test_is_non_folder_listing_covers_tag_views_but_not_real_children`).
#[test]
fn compare_mark_refuses_a_non_filesystem_shell_on_either_side() {
    for shell in [
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        "::{26EE0668-A00A-44D7-9371-BEB064C98683}",
    ] {
        for pane in [0usize, 1usize] {
            let (mut setup, dialogs) = setup_compare_panes();
            dialogs.push_compare_result(Some(CompareCriteria::default()));
            setup.state.ui.pane_manager.panes[pane]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::Shell(shell.to_string()));

            let res = with_modal_pump(&mut setup.state, |s, w| {
                FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
            });
            assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
            assert!(
                dialogs.compare_other_path.lock().unwrap().is_none(),
                "the condition dialog should not be shown when {shell} is in pane {pane}"
            );
            for index in 0..4 {
                assert!(
                    !is_checked(&setup, 0, index),
                    "nothing should be marked when {shell} is in pane {pane}"
                );
            }
        }
    }
}

/// If the listing of either pane changes while the condition dialog is open, nothing is marked even
/// when it is confirmed (#2283). The synthetic-view check and the index from before opening belong
/// to the listing at the time of opening, so if the own pane changes to search results the marks
/// would land on other files of the same name, and if the opposite pane changes they would result
/// from a comparison with the old index.
#[test]
fn compare_mark_skips_marking_when_a_pane_moved_while_the_dialog_was_open() {
    use crate::domain::virtual_path::SearchQuery;

    let search = VirtualPath::Search {
        base: Box::new(VirtualPath::from_string("C:\\test_dir")),
        query: Box::new(SearchQuery::new("txt")),
    };
    // (the own pane changes to search results) / (the opposite pane moves to another folder)
    for (pane, path) in [
        (0usize, search),
        (1usize, VirtualPath::from_string("C:\\elsewhere")),
    ] {
        let (mut setup, dialogs) = setup_compare_panes();
        dialogs.push_compare_result(Some(CompareCriteria::default()));
        let moved = path.clone();
        dialogs.run_during_compare_dialog(move |state| {
            state.ui.pane_manager.panes[pane]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(moved);
        });

        with_modal_pump(&mut setup.state, |s, w| {
            FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
        });
        assert!(
            dialogs.compare_other_path.lock().unwrap().is_some(),
            "precondition: at open time both are ordinary folders, so the condition dialog appears"
        );
        for index in 0..4 {
            assert!(
                !is_checked(&setup, 0, index),
                "nothing should be marked if pane {pane} moves to {path:?} during the modal"
            );
        }
    }
}

// ---- Extended conditions of the folder comparison mark (#1349) ----

fn criteria_only(set: impl FnOnce(&mut CompareCriteria)) -> CompareCriteria {
    let mut c = CompareCriteria {
        missing: false,
        newer: false,
        size_differs: false,
        exists: false,
        same_name_size: false,
        content_equal: false,
    };
    set(&mut c);
    c
}

/// If the conditions need no reading, no job is submitted and the marking is done on the spot.
#[test]
fn compare_mark_without_content_condition_marks_at_once() {
    let (mut setup, dialogs) = setup_compare_panes();
    dialogs.push_compare_result(Some(criteria_only(|c| c.exists = true)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });

    assert!(
        !is_checked(&setup, 0, 1),
        "an item not in the opposite pane should not match \"exists\""
    );
    assert!(is_checked(&setup, 0, 2), "an item in both should be marked");
    assert!(is_checked(&setup, 0, 3), "an item in both should be marked");
    assert!(setup.state.ui.pending_compare_mark.is_empty());
}

/// Lines up same-named files whose real entities differ between left and right. a.txt has the
/// same content, b.txt has the same size but different content, and c.txt has a different size
/// (outside the content comparison).
fn setup_content_compare_panes() -> (TestSetup, Arc<MockDialogService>) {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let file_at = |setup: &TestSetup, dir: &str, name: &str, data: &[u8]| {
        let path = std::path::PathBuf::from(dir).join(name);
        setup.fs.set_read_data(path.clone(), data.to_vec());
        FileItem::new(
            name.to_string(),
            path,
            FileType::File,
            data.len() as u64,
            None,
            0,
        )
    };
    let active = vec![
        parent_dir_item(),
        file_at(&setup, r"C:\left", "a.txt", b"abc"),
        file_at(&setup, r"C:\left", "b.txt", b"abc"),
        file_at(&setup, r"C:\left", "c.txt", b"abc"),
    ];
    let other = vec![
        parent_dir_item(),
        file_at(&setup, r"C:\right", "a.txt", b"abc"),
        file_at(&setup, r"C:\right", "b.txt", b"abd"),
        file_at(&setup, r"C:\right", "c.txt", b"abcd"),
    ];
    setup.attach_list_views(active, other);
    (setup, dialogs)
}

/// "Content matches" compares only pairs of the same name and size with a job, and after
/// completion marks only the ones that matched.
///
/// The left and right paths are made different, so if the comparison partner is mixed up (compared
/// with itself) even b.txt looks like a match and the test fails.
#[test]
fn compare_mark_by_content_marks_only_identical_files_after_the_job() {
    let (mut setup, dialogs) = setup_content_compare_panes();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_compare_result(Some(criteria_only(|c| c.content_equal = true)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    // Nothing is marked until the job finishes.
    assert!(!is_checked(&setup, 0, 1));
    let id = *setup
        .state
        .ui
        .pending_compare_mark
        .keys()
        .next()
        .expect("the wait info of the content comparison job should be registered");
    notifier.wait_for_completion(crate::application::job_manager::file_op::COMPARE_CONTENT);
    let pending = setup.state.ui.pending_compare_mark.remove(&id).unwrap();
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        is_checked(&setup, 0, 1),
        "a.txt, whose content matches, should be marked"
    );
    assert!(
        !is_checked(&setup, 0, 2),
        "b.txt, whose content differs, should not be marked"
    );
    assert!(
        !is_checked(&setup, 0, 3),
        "c.txt, whose size differs, should not be marked"
    );
}

/// When two rows of the same name and size are lined up in the own pane (search results), only the
/// row whose content matched is marked.
///
/// If the verdict were recorded by name, even the readme.txt in y (whose content differs) would be
/// dragged along by the verdict for x and marked, and used for deleting duplicates it would delete
/// even what is not a duplicate.
#[test]
fn compare_mark_by_content_does_not_spread_to_same_named_rows() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let file_at = |setup: &TestSetup, path: &str, data: &[u8]| {
        let path = std::path::PathBuf::from(path);
        setup.fs.set_read_data(path.clone(), data.to_vec());
        FileItem::new(
            "readme.txt".to_string(),
            path,
            FileType::File,
            data.len() as u64,
            None,
            0,
        )
    };
    let active = vec![
        parent_dir_item(),
        file_at(&setup, r"C:\found\x\readme.txt", b"abc"),
        file_at(&setup, r"C:\found\y\readme.txt", b"abd"),
    ];
    let other = vec![
        parent_dir_item(),
        file_at(&setup, r"C:\right\readme.txt", b"abc"),
    ];
    setup.attach_list_views(active, other);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_compare_result(Some(criteria_only(|c| c.content_equal = true)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    let id = *setup
        .state
        .ui
        .pending_compare_mark
        .keys()
        .next()
        .expect("the wait info of the content comparison job should be registered");
    notifier.wait_for_completion(crate::application::job_manager::file_op::COMPARE_CONTENT);
    let pending = setup.state.ui.pending_compare_mark.remove(&id).unwrap();
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        is_checked(&setup, 0, 1),
        "x, whose content matches, should be marked"
    );
    assert!(
        !is_checked(&setup, 0, 2),
        "y, which has the same name but different content, should not be marked"
    );
}

/// If there is not a single pair of the same name and size, there is nothing to read, so no job is
/// submitted.
#[test]
fn compare_mark_by_content_without_pairs_does_not_submit_a_job() {
    let (mut setup, dialogs) = setup_compare_panes();
    // Every row other than `..` has a name not in the opposite pane.
    setup.attach_list_views(
        vec![parent_dir_item(), compare_item("only.txt", 10, 100)],
        vec![parent_dir_item(), compare_item("other.txt", 10, 100)],
    );
    dialogs.push_compare_result(Some(criteria_only(|c| {
        c.content_equal = true;
        c.missing = true;
    })));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });

    assert!(setup.state.ui.pending_compare_mark.is_empty());
    assert!(
        is_checked(&setup, 0, 1),
        "the other conditions should take effect on the spot"
    );
}

/// Builds the listing that was shown in the pane at submission time, with only the path replaced
/// (the tab is the current one).
fn shown_listing(
    setup: &TestSetup,
    pane: usize,
    path: VirtualPath,
) -> crate::presentation::windows::window_state::ShownListing {
    crate::presentation::windows::window_state::ShownListing {
        pane,
        view_id: setup.state.ui.pane_manager.panes[pane].active_tab().view_id,
        path,
    }
}

/// The current paths of both panes.
fn current_paths(setup: &TestSetup) -> (VirtualPath, VirtualPath) {
    let panes = &setup.state.ui.pane_manager.panes;
    (
        panes[0].get_current_path().clone(),
        panes[1].get_current_path().clone(),
    )
}

/// Builds the wait info for completion by hand (the paths of the own pane and the opposite pane at
/// submission time are given as arguments).
fn pending_compare_mark(
    setup: &TestSetup,
    own_path: VirtualPath,
    other_path: VirtualPath,
    equal: &[&str],
) -> crate::presentation::windows::window_state::PendingCompareMark {
    use crate::application::folder_compare::{ContentCompareResult, FolderIndex};
    use crate::domain::file_system::NameEquivalence;
    use crate::domain::timestamp_tolerance::TimestampTolerance;
    let mut index = FolderIndex::new(NameEquivalence::IgnoreCase, TimestampTolerance::default());
    setup.state.ui.pane_manager.panes[1]
        .active_tab()
        .list_view
        .as_ref()
        .unwrap()
        .for_each_unfiltered_item(&mut |item| index.add(item));
    crate::presentation::windows::window_state::PendingCompareMark {
        collected: Arc::new(Mutex::new(ContentCompareResult {
            equal: equal.iter().map(std::path::PathBuf::from).collect(),
            unreadable: Vec::new(),
        })),
        index,
        criteria: criteria_only(|c| c.content_equal = true),
        own: shown_listing(setup, 0, own_path),
        other: shown_listing(setup, 1, other_path),
    }
}

/// If the listing moved to another folder during the comparison, nothing is marked. Marks are
/// applied by name, so they would jump to a same-named file in the folder it moved to.
#[test]
fn compare_mark_by_content_skips_marking_when_the_view_moved() {
    let (mut setup, _dialogs) = setup_content_compare_panes();
    let elsewhere = VirtualPath::from_physical(std::path::PathBuf::from(r"C:\elsewhere"));
    let (_, other_now) = current_paths(&setup);
    let pending = pending_compare_mark(&setup, elsewhere, other_now, &[r"C:\left\a.txt"]);

    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        !is_checked(&setup, 0, 1),
        "nothing should be marked if the listing changed"
    );
}

/// Nothing is marked even if **only the opposite pane** moved to another folder during the
/// comparison. The contents compared against the index belong to the old folder and are not the
/// result of comparing with the partner now on screen (PR#2282 review P2).
#[test]
fn compare_mark_by_content_skips_marking_when_the_other_pane_moved() {
    let (mut setup, _dialogs) = setup_content_compare_panes();
    let elsewhere = VirtualPath::from_physical(std::path::PathBuf::from(r"C:\elsewhere"));
    let (own_now, _) = current_paths(&setup);
    let pending = pending_compare_mark(&setup, own_now, elsewhere, &[r"C:\left\a.txt"]);

    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        !is_checked(&setup, 0, 1),
        "nothing should be marked if the opposite pane's listing changed"
    );
}

/// Nothing is marked from the result of an aborted job (pairs that were not examined would get
/// mixed into the "does not match" side). The test also confirms that with the same wait info an
/// `Ok` does mark, which guarantees that the material for the check is correct.
#[test]
fn compare_mark_by_content_does_not_mark_when_cancelled() {
    let (mut setup, _dialogs) = setup_content_compare_panes();
    let (own_now, other_now) = current_paths(&setup);

    let pending = pending_compare_mark(
        &setup,
        own_now.clone(),
        other_now.clone(),
        &[r"C:\left\a.txt"],
    );
    FolderCompareController::on_content_compare_complete(
        &mut setup.state,
        pending,
        &Err(crate::domain::error::AppError::OperationCancelled),
    );
    assert!(
        !is_checked(&setup, 0, 1),
        "nothing should be marked if aborted"
    );

    let pending = pending_compare_mark(&setup, own_now, other_now, &[r"C:\left\a.txt"]);
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));
    assert!(
        is_checked(&setup, 0, 1),
        "completing with the same material should mark"
    );
}

// ---- Folder sync (#940) ----

/// Builds the completion wait info of the scan job with an already scanned diff.
///
/// The scan itself is tested on the `SyncScanJob` side, so here only the route preview → run
/// "after the diff is ready" is checked.
fn pending_sync(setup: &TestSetup, scan: SyncScan) -> PendingSync {
    let panes = &setup.state.ui.pane_manager.panes;
    PendingSync {
        collected: Arc::new(Mutex::new(scan)),
        source_root: panes[0].get_current_path().clone(),
        target_root: panes[1].get_current_path().clone(),
        source_fs: panes[0].get_current_fs(),
        target_fs: panes[1].get_current_fs(),
        timestamp_tolerance: Default::default(),
        overrides: Default::default(),
    }
}

/// A scan result with only "a.txt, which exists only on the left".
fn one_difference(setup: &TestSetup) -> SyncScan {
    let target_parent = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();
    SyncScan {
        entries: vec![SyncEntry {
            relative: "a.txt".to_string(),
            is_dir: false,
            size: 10,
            source: Some(
                setup.state.ui.pane_manager.panes[0]
                    .get_current_path()
                    .join("a.txt")
                    .expect("a location that has children"),
            ),
            target: None,
            target_parent,
            diff: ItemDiff {
                missing: true,
                ..ItemDiff::default()
            },
            source_parent: setup.state.ui.pane_manager.panes[0]
                .get_current_path()
                .clone(),
            target_size: 0,
            kind_mismatch: false,
            target_is_link: false,
            content: ContentVerdict::NotCompared,
            target_untrashable: false,
        }],
        skipped_links: 0,
        unreadable: 0,
        compared_content: false,
        unreadable_files: 0,
    }
}

#[test]
fn folder_sync_needs_two_panes() {
    // In a single pane there is no sync partner. No scan job may be submitted.
    let mut setup = TestSetup::new();
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert!(setup.state.ui.pending_folder_sync.is_empty());
}

#[test]
fn folder_sync_scans_from_the_active_pane_toward_the_other() {
    // The direction is active pane → opposite pane. If it were reversed, the overwrite direction
    // would flip on every sync.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\other_dir");
    // The initial location of the active pane is directly under the drive, and it has the opposite
    // pane beneath it, i.e. a setup that is rejected at the entry point. Move both to 2 folders
    // with no overlap before having the scan run.
    crate::presentation::windows::window_state::NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("the active pane should be movable to another folder");
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    let pending = setup
        .state
        .ui
        .pending_folder_sync
        .values()
        .next()
        .expect("the wait info of the scan job should be registered");
    let panes = &setup.state.ui.pane_manager.panes;
    assert_eq!(&pending.source_root, panes[0].get_current_path());
    assert_eq!(&pending.target_root, panes[1].get_current_path());
}

#[test]
fn folder_sync_refuses_overlapping_folders() {
    // If the opposite pane is the parent of the active pane, the mirror tries to delete the active
    // pane itself as an item that "exists only on the right" (the run does the delete first). Even
    // the scan must not start. The setup is nested: the active pane is directly under the drive
    // (the initial location) and the opposite pane is beneath it.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert!(
        setup.state.ui.pending_folder_sync.is_empty(),
        "no scan should be submitted for a nested combination"
    );
}

#[test]
fn folder_sync_previews_unreadable_branches_even_without_differences() {
    // Since there are branches that could not be scanned, the preview is incomplete. Ending with
    // "No differences found" would mislead the user into thinking even the unreadable parts are
    // synced, so a preview showing the count is displayed.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let scan = SyncScan {
        unreadable: 2,
        ..SyncScan::default()
    };
    let pending = pending_sync(&setup, scan.clone());
    dialogs.push_sync_preview_result(None);

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(
        dialogs.sync_preview_scan.lock().unwrap().as_ref(),
        Some(&scan)
    );
}

/// Whether the preview opened with the scan result `scan` (if it did, the scan result passed to
/// it).
fn previewed_scan(scan: SyncScan) -> Option<SyncScan> {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let pending = pending_sync(&setup, scan);
    dialogs.push_sync_preview_result(None);

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    dialogs.sync_preview_scan.lock().unwrap().clone()
}

#[test]
fn folder_sync_shows_no_preview_when_content_was_compared_and_nothing_differs() {
    // If the content was compared too and there is zero diff, do not make the user do an operation
    // that only closes an empty listing. The result is returned as a toast.
    assert_eq!(
        previewed_scan(SyncScan {
            compared_content: true,
            ..SyncScan::default()
        }),
        None
    );
}

/// If a scan that did not compare content has zero diff, the preview is opened even though it is
/// empty (#1383 PR#2731 review).
///
/// A file with the same date and size but different content does not show up in the diff of a scan
/// without content comparison. "Compare content too" exists only in the preview, so closing here
/// with a toast would remove the entry point for starting that comparison. Fails when: the
/// zero-diff check does not look at `compared_content`.
#[test]
fn folder_sync_previews_an_empty_scan_that_did_not_compare_content() {
    let scan = SyncScan::default();
    assert_eq!(previewed_scan(scan.clone()), Some(scan));
}

/// Even if there are only files whose content could not be read, it does not end with "No
/// differences found" (#1383 PR#2731 review).
///
/// A pair with the same date and size whose content could not be read drops out of the listing and
/// only the count remains. Closing with a toast would look as if a match had been confirmed.
/// Fails when: the zero-diff check does not look at `unreadable_files`.
#[test]
fn folder_sync_previews_files_whose_content_could_not_be_read() {
    let scan = SyncScan {
        compared_content: true,
        unreadable_files: 1,
        ..SyncScan::default()
    };
    assert_eq!(previewed_scan(scan.clone()), Some(scan));
}

/// Even if there are only links that were excluded from the sync, it does not end with "No
/// differences found" (#2732).
///
/// A junction on the right paired with a real folder on the left is not descended into, no row is
/// shown, and only the count remains. Closing with a toast would make everything inside the left
/// folder look synced. Fails when: the zero-diff check does not look at `skipped_links`.
#[test]
fn folder_sync_previews_a_scan_that_only_skipped_links() {
    let scan = SyncScan {
        compared_content: true,
        skipped_links: 1,
        ..SyncScan::default()
    };
    assert_eq!(previewed_scan(scan.clone()), Some(scan));
}

#[test]
fn folder_sync_previews_the_scanned_differences_with_both_paths() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let scan = one_difference(&setup);
    let pending = pending_sync(&setup, scan.clone());
    dialogs.push_sync_preview_result(None);

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(
        dialogs.sync_preview_scan.lock().unwrap().as_ref(),
        Some(&scan)
    );
    let panes = &setup.state.ui.pane_manager.panes;
    assert_eq!(
        dialogs.sync_preview_paths.lock().unwrap().clone(),
        Some((
            panes[0].get_current_path().address_bar_path(),
            panes[1].get_current_path().address_bar_path()
        ))
    );
}

#[test]
fn folder_sync_remembers_the_approved_mode_for_the_next_run() {
    // The main use is to sync other folders in the same mode. Use it as the next initial value.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    let pending = pending_sync(&setup, one_difference(&setup));
    let plan = SyncPlan::from_scan(&one_difference(&setup), SyncMode::Mirror);
    dialogs.push_sync_preview_result(Some(plan));

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(
        setup.state.ui.ui_components.sync_mode,
        Some(SyncMode::Mirror)
    );
}

#[test]
fn folder_sync_keeps_the_previous_mode_when_the_preview_is_cancelled() {
    // Canceling is not an expression of intent that "this mode is fine". It does not overwrite the
    // previous choice.
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.state.ui.ui_components.sync_mode = Some(SyncMode::Mirror);
    let pending = pending_sync(&setup, one_difference(&setup));
    dialogs.push_sync_preview_result(None);

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(
        setup.state.ui.ui_components.sync_mode,
        Some(SyncMode::Mirror)
    );
}

/// Toggling "Compare content too" (#1383) remembers the choice, **submits the scan of the same
/// origin again**, and carries the per-row overrides over to the next preview.
///
/// Fails when: `Rescan` is treated as a cancel / the overrides are not put on `pending` / the
/// choice is not written to `sync_options` (without that the rescan does not read content).
#[test]
fn folder_sync_rescan_resubmits_the_scan_with_the_new_options_and_overrides() {
    use crate::application::folder_sync::{SyncChoice, SyncOptions, SyncOverrides};
    use crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome;

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    let scan = one_difference(&setup);
    let pending = pending_sync(&setup, scan.clone());
    let (source_root, target_root) = (pending.source_root.clone(), pending.target_root.clone());
    let mut overrides = SyncOverrides::default();
    overrides.set(&scan.entries[0], SyncChoice::Skip);
    let options = SyncOptions {
        ignore_date: true,
        compare_content: true,
    };
    dialogs.push_sync_preview_outcome(SyncPreviewOutcome::Rescan {
        mode: SyncMode::Mirror,
        options,
        overrides: overrides.clone(),
    });

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });

    assert_eq!(setup.state.ui.ui_components.sync_options, Some(options));
    assert_eq!(
        setup.state.ui.ui_components.sync_mode,
        Some(SyncMode::Mirror)
    );
    let resubmitted = setup
        .state
        .ui
        .pending_folder_sync
        .values()
        .next()
        .expect("a rescan should be submitted");
    assert_eq!(resubmitted.overrides, overrides);
    assert_eq!(resubmitted.source_root, source_root);
    assert_eq!(resubmitted.target_root, target_root);
}

/// The preview receives the mode and options remembered in the session and the carried-over
/// overrides as they are (#1383).
#[test]
fn folder_sync_hands_the_remembered_options_and_overrides_to_the_preview() {
    use crate::application::folder_sync::{SyncChoice, SyncOptions};

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    let options = SyncOptions {
        ignore_date: true,
        compare_content: false,
    };
    setup.state.ui.ui_components.sync_options = Some(options);
    let scan = one_difference(&setup);
    let mut pending = pending_sync(&setup, scan.clone());
    pending.overrides.set(&scan.entries[0], SyncChoice::Skip);
    let overrides = pending.overrides.clone();
    dialogs.push_sync_preview_result(None);

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(
        dialogs.sync_preview_initial.lock().unwrap().clone(),
        Some((SyncMode::Update, options, overrides))
    );
}

/// The options of the plan that was run are also remembered as the next initial value (#1383;
/// treated the same as `sync_mode`).
#[test]
fn folder_sync_remembers_the_approved_options_for_the_next_run() {
    use crate::application::folder_sync::{SyncOptions, SyncOverrides};

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    let pending = pending_sync(&setup, one_difference(&setup));
    let options = SyncOptions {
        ignore_date: true,
        compare_content: false,
    };
    let plan = SyncPlan::build(
        &one_difference(&setup),
        SyncMode::Update,
        options,
        &SyncOverrides::default(),
    );
    dialogs.push_sync_preview_result(Some(plan));

    with_modal_pump(&mut setup.state, |_, w| {
        FolderSyncController::on_scan_complete(w, pending)
    });
    assert_eq!(setup.state.ui.ui_components.sync_options, Some(options));
}

#[test]
fn test_handle_navigation_unknown_id() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // Test with an unknown/unmapped command ID
    let unknown_id = 99999u32;
    let res = NavigationHandler::handle(window, &mut setup.state, unknown_id);

    assert!(res.is_none());
}

// ===== Dispatch coverage (#1197) =====

/// Command ids that intentionally have no dispatch, and the reason.
///
/// Only the ids listed here are allowed to be "an item in the menu that does nothing when
/// pressed". When adding one, **write the reason** (so that no implicit slip-through remains). If
/// the reason is "not implemented yet", that is a matter to fix on the wiring side, not in the
/// allowlist.
const UNDISPATCHED_ON_PURPOSE: &[(usize, &str)] = &[
    (
        menu::IDM_VIEW_COL_NAME,
        "the Name column is mandatory (prevents zero columns). It is only put in the column header \
         menu as a checked, disabled item, cannot be selected and does not fire a command \
         (add_check_item in main_window_actions.rs)",
    ),
    (
        menu::IDM_VIEW_COL_AUTOFIT,
        "column width auto-fit (#1499). The target column is determined from the right-clicked \
         coordinates, so it cannot be carried by a command id (#1440). A stable ID is put in the \
         popup's payload and the act of `show_column_menu` runs it right after the menu closes \
         (it is not sent through WM_COMMAND)",
    ),
    (
        menu::IDM_VIEW_COL_AUTOFIT_ALL,
        "auto-fit of all columns (#1499). It is handled by the same act as the single-column \
         version, so the pair is kept together here (routing only one through WM_COMMAND would \
         split the same operation into 2 routes)",
    ),
    (
        menu::IDM_TAB_COLOR_NONE,
        "tab colors (#1437) are only for the tab's right-click menu. The target is the tab that was \
         clicked, so it cannot be carried by a command id (#1440) and is dispatched by \
         TabMenuCommand (TabMenuAction::SetColor)",
    ),
    (
        menu::IDM_TAB_COLOR_RED,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_ORANGE,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_YELLOW,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_GREEN,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_BLUE,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_PURPLE,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
    (
        menu::IDM_TAB_COLOR_GRAY,
        "tab color (#1437). Via TabMenuCommand, for the same reason as IDM_TAB_COLOR_NONE",
    ),
];

/// Every defined command id reaches some handler (#1197).
///
/// `IDM_HELP_ABOUT` of #1183 had its id definition, its `MENUBAR` listing and its `COMMANDS`
/// registration all in place, yet `command_handler` had no branch for it anywhere; compilation,
/// clippy and `cargo test` were all green, and it showed up only on a real machine as "nothing
/// happens when pressed". The existing id checks only looked at the formal side (duplicates,
/// numbering, band boundaries, definition location, key prefixes), and **there was not a single
/// check that looks at whether it is actually dispatched**.
///
/// `ALL_MENU_IDS` is the reference because it is a **superset** of the `MENUBAR` listing ∪ the
/// `COMMANDS` registration ∪ the `BINDINGS` bindings (all 3 routes reference `IDM_*` constants, so
/// they are structurally subsets). Whichever route an id is added from, it is caught without
/// omission.
///
/// The handlers are never called. Running them all by brute force would reach modal dialogs and
/// real file operations and the test would never return (the same reason `TestSetup` replaces the
/// real `WindowsDialogService`).
#[test]
fn every_command_id_reaches_a_handler() {
    let handled: std::collections::HashSet<usize> = super::HANDLED_ID_TABLES
        .iter()
        .flat_map(|ids| ids.iter().copied())
        .collect();

    let missing: Vec<&str> = menu::ALL_MENU_IDS
        .iter()
        .filter(|&&(_, id)| {
            !handled.contains(&id)
                && !UNDISPATCHED_ON_PURPOSE
                    .iter()
                    .any(|&(allowed, _)| allowed == id)
        })
        .map(|&(name, _)| name)
        .collect();

    assert!(
        missing.is_empty(),
        "command ids are defined but no command_handler has a branch for them: {missing:?}. \
         They appear in the menu and palette but do nothing when pressed (#1183). Add an arm to \
         dispatch_commands! of the relevant handler, or, if intentionally unwired, put them in \
         UNDISPATCHED_ON_PURPOSE with a reason"
    );
}

/// No stale entries remain in the allowlist (#1197).
///
/// If an id was wired later but is left in the allowlist, it stays outside the coverage check.
#[test]
fn undispatched_allowlist_has_no_stale_entries() {
    let handled: std::collections::HashSet<usize> = super::HANDLED_ID_TABLES
        .iter()
        .flat_map(|ids| ids.iter().copied())
        .collect();

    for &(id, reason) in UNDISPATCHED_ON_PURPOSE {
        assert!(
            !handled.contains(&id),
            "id={id} is already wired, so remove it from UNDISPATCHED_ON_PURPOSE (reason: {reason})"
        );
        assert!(
            menu::ALL_MENU_IDS.iter().any(|&(_, defined)| defined == id),
            "id={id} is not a defined IDM_* (was it removed from define_menu_ids!?)"
        );
    }
}

/// The `HANDLED_IDS` of the handlers are pairwise disjoint (#1197).
///
/// In the chain the handler placed first wins, so for an overlapping id the later stage goes
/// silent. `HANDLED_IDS` is derived from the branches themselves, so an overlap directly means
/// "there are implementations in 2 places".
#[test]
fn handler_id_tables_do_not_overlap() {
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for ids in super::HANDLED_ID_TABLES {
        for &id in *ids {
            assert!(
                seen.insert(id),
                "id={id} is in the HANDLED_IDS of several handlers (the later stage goes silent)"
            );
        }
    }
}

// ---- File verification (#643) ----

/// Puts items in the active pane's listing and checks the given indexes (multi-selection).
///
/// `get_selected_file_items` prefers the checked items and falls back to the focused row if there
/// are none, so building a multi-selection requires touching the check side.
fn attach_checked_items(setup: &mut TestSetup, items: Vec<FileItem>, checked: &[i32]) {
    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(items)));
    *view.checked_indices.lock().unwrap() = checked.to_vec();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
}

/// Installs a list of three files with the cursor on row 0 and, if `heading` is `Some`, a group
/// heading holding the keyboard focus (#3122), and returns the view's call log.
fn attach_space_view(setup: &mut TestSetup, heading: Option<usize>) -> Arc<Mutex<Vec<String>>> {
    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(vec![
        verify_file("w.txt", 1),
        verify_file("x.txt", 1),
        verify_file("y.txt", 1),
    ])));
    *view.item_count.lock().unwrap() = 3;
    *view.selected_index.lock().unwrap() = Some(0);
    *view.focused_group.lock().unwrap() = heading;
    let calls = Arc::clone(&view.calls);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
    calls
}

/// #3122: `Space` on a focused group heading collapses / expands the group and leaves the marks
/// and the cursor alone. In the grid ↑ / ↓ onto a heading keep the item the cursor left as the
/// current row, so a toggle that looks only at the current row marks that item behind the heading
/// and advances past it.
#[test]
fn select_toggle_on_a_focused_heading_toggles_the_group_without_marking() {
    let mut setup = TestSetup::new();
    let calls = attach_space_view(&mut setup, Some(2));
    let view_id = setup.state.ui.pane_manager.panes[0].active_tab().view_id;
    assert!(
        !setup.state.ui.roles_updater.has_view(view_id),
        "premise: the resolution layer has no items for the view yet"
    );

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_SELECT_TOGGLE as u32)
    });
    assert_eq!(res, Some(LRESULT(0)));

    let calls = calls.lock().unwrap().clone();
    assert!(
        calls.contains(&"toggle_focused_group(2)".to_string()),
        "the focused heading's group should be toggled: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("toggle_selection(") || c.starts_with("set_selected_item(")),
        "the item behind the heading should be neither marked nor left: {calls:?}"
    );
    assert!(!is_checked(&setup, 0, 0), "row 0 should stay unmarked");
    // This route sends no `ILVN_GROUP_CHANGED`, so the command's own resync is the only thing
    // that hands the changed visible set to the resolution layer.
    assert!(
        setup.state.ui.roles_updater.has_view(view_id),
        "the visible items should be resynced to the resolution layer"
    );
}

/// Control for #3122: with no heading focused, `Space` still marks the cursor row and advances.
/// Fails if the heading branch swallows the item case.
#[test]
fn select_toggle_on_an_item_still_marks_and_advances() {
    let mut setup = TestSetup::new();
    let calls = attach_space_view(&mut setup, None);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_SELECT_TOGGLE as u32)
    });
    assert_eq!(res, Some(LRESULT(0)));

    let calls = calls.lock().unwrap().clone();
    assert!(
        calls.contains(&"toggle_selection(0)".to_string())
            && calls.contains(&"set_selected_item(1)".to_string()),
        "the cursor row should be marked and the cursor advanced: {calls:?}"
    );
    assert!(is_checked(&setup, 0, 0), "row 0 should be marked");
}

fn verify_file(name: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
        FileType::File,
        size,
        None,
        0,
    )
}

fn verify_dir(name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
        FileType::Directory,
        0,
        None,
        0,
    )
}

/// The id from the menu / palette reaches the controller and the selected files are computed.
///
/// **Folders are dropped from the targets** (otherwise it turns into a different feature, a
/// recursive hash of the contents). The test looks even at what the job actually read, so it fails
/// if the filter at the entry point is not working. The wait uses the completion notification
/// (#1076 / #1143), not a fixed sleep.
#[test]
fn file_verify_hashes_selected_files_and_skips_folders() {
    let mut setup = TestSetup::new();
    setup.fs.set_read_data(
        std::path::PathBuf::from(r"C:\test_dir\a.bin"),
        b"abc".to_vec(),
    );
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.bin", 3), verify_dir("sub")],
        &[0, 1],
    );
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_FILE_VERIFY as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");

    let pending = setup
        .state
        .ui
        .pending_file_verify
        .values()
        .next()
        .expect("the wait info of the computation job should be registered");
    let collected = pending.collected.clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::HASH_FILES);

    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries
            .iter()
            .map(|e| e.target.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.bin"],
        "folders should be dropped from the targets"
    );
    // Only the selected files were actually read (the core of showing that the filter at the entry
    // point works).
    //
    // **The result itself is not asserted.** This pane is a mock FS that claims a physical path
    // (`C:\test_dir`), so the real `AuthenticodeVerifier` is plugged in for signature
    // verification. For a path that does not exist, the mark of the real entity cannot be taken,
    // and as the #1240 rule "do not treat what cannot be verified as verified" says, the entry
    // becomes indeterminate (the rule itself is covered by the job-side tests).
    assert!(
        setup
            .fs
            .get_calls()
            .contains(&CallLog::OpenRead(std::path::PathBuf::from(
                r"C:\test_dir\a.bin"
            ))),
        "the selected file was not read: {:?}",
        setup.fs.get_calls()
    );
}

/// If only folders are selected, no job is started.
///
/// If it were submitted, the progress dialog would open and close immediately and no result would
/// appear (it would look as if nothing had happened).
#[test]
fn file_verify_does_not_submit_a_job_when_only_folders_are_selected() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_dir("sub")], &[0]);
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_FILE_VERIFY as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert!(
        setup.state.ui.pending_file_verify.is_empty(),
        "a job must not be submitted when there is no target"
    );
}

/// `..` is not a target (the same entry guard as #1113). The `FileItem` of `..` has the parent
/// folder itself as its path, so letting it through would go and read the parent of the current
/// folder.
#[test]
fn file_verify_ignores_the_parent_dir_entry() {
    let mut setup = TestSetup::new();
    let parent = FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    attach_checked_items(&mut setup, vec![parent], &[0]);
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_FILE_VERIFY as u32);
    assert!(
        setup.state.ui.pending_file_verify.is_empty(),
        "a computation must not be started on `..`"
    );
}

/// When the computation finishes, what was collected is passed to the result dialog as it is.
#[test]
fn file_verify_shows_the_collected_results() {
    use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget, hash_stream};
    use crate::presentation::windows::window_state::{FileVerifyController, PendingVerify};

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let mut data: &[u8] = b"abc";
    let outcome = hash_stream(&mut data, &HashAlgorithm::ALL, None, None, &|_| {}).unwrap();
    let pending = PendingVerify {
        collected: Arc::new(Mutex::new(vec![FileHashEntry {
            target: HashTarget {
                path: std::path::PathBuf::from(r"C:\test_dir\a.bin"),
                name: "a.bin".to_string(),
                size: 3,
            },
            outcome: Ok(outcome),
            signature: None,
        }])),
        signature_checked: true,
    };

    with_modal_pump(&mut setup.state, |_, w| {
        FileVerifyController::on_hash_complete(w, pending)
    });

    let calls = dialogs.file_verify_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the result dialog should open once");
    assert_eq!(calls[0].len(), 1);
    assert_eq!(calls[0][0].target.name, "a.bin");
    // "Whether it was a target for signature verification" changes the dialog's wording (#1240). It
    // cannot be derived from the result, so check that the decision made at submission time is
    // passed along as it is.
    assert_eq!(
        *dialogs.file_verify_signature_checked.lock().unwrap(),
        vec![true]
    );
}

/// If nothing was collected, the dialog is not shown (it would be an empty listing that can only
/// be closed).
///
/// This can happen when the job is canceled right after submission.
#[test]
fn file_verify_does_not_open_an_empty_result_dialog() {
    use crate::presentation::windows::window_state::{FileVerifyController, PendingVerify};

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let pending = PendingVerify {
        collected: Arc::new(Mutex::new(Vec::new())),
        signature_checked: true,
    };

    with_modal_pump(&mut setup.state, |_, w| {
        FileVerifyController::on_hash_complete(w, pending)
    });

    assert!(
        dialogs.file_verify_calls.lock().unwrap().is_empty(),
        "the dialog must not open when there is no result"
    );
}

// ---- Checksum files (#1391) ----

/// Places the pane's current location on the items' folder (`C:\test_dir`). The default current
/// location of TestSetup is `C:\`, and the mock FS cannot enumerate it (this is needed because the
/// write destination and the verification reference are the current location).
fn enter_test_dir(setup: &mut TestSetup) {
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::from_physical(std::path::PathBuf::from(
            r"C:\test_dir",
        )));
}

/// Create: the id reaches the controller, the job runs with the confirmed values of the options
/// dialog, and a checksum file of only the selected files (folders are dropped) is written to the
/// current location.
#[test]
fn create_checksum_writes_the_file_chosen_in_the_dialog() {
    use crate::application::checksum_file::{ChecksumCreateMode, ChecksumFormat};
    use crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice;

    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    setup.fs.set_read_data(
        std::path::PathBuf::from(r"C:\test_dir\a.bin"),
        b"abc".to_vec(),
    );
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.bin", 3), verify_dir("sub")],
        &[0, 1],
    );
    let dialogs = setup.attach_dialog_service();
    dialogs
        .checksum_create_results
        .lock()
        .unwrap()
        .push_back(Some(ChecksumCreateChoice {
            format: ChecksumFormat::Sha256,
            mode: ChecksumCreateMode::Combined {
                name: "out.sha256".to_string(),
            },
        }));
    let (notifier, _rx) = setup.attach_job_manager_capturing();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    let calls = dialogs.checksum_create_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the options dialog should open once");
    assert_eq!(
        calls[0].file_count, 1,
        "folders should be dropped from the targets"
    );
    assert_eq!(calls[0].single_name.as_deref(), Some("a.bin"));
    assert_eq!(
        setup.state.ui.pending_create_checksum.len(),
        1,
        "should be registered in the completion wait"
    );

    notifier.wait_for_completion(crate::application::job_manager::file_op::CREATE_CHECKSUM);
    let written = setup
        .fs
        .get_write_data(&std::path::PathBuf::from(r"C:\test_dir\out.sha256"))
        .expect("the checksum file should be written to the current location");
    assert_eq!(
        String::from_utf8(written).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *a.bin\n"
    );
}

/// Create: if an SFV is about to write a name starting with `;`, it is refused without submitting
/// the job (verification skips it as a comment, so it would silently drop out). The job's
/// `InvalidFileName` does not convey the reason, so this is done at the entry point.
#[test]
fn create_checksum_refuses_sfv_for_names_starting_with_a_semicolon() {
    use crate::application::checksum_file::{ChecksumCreateMode, ChecksumFormat};
    use crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice;

    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    attach_checked_items(&mut setup, vec![verify_file(";semi.txt", 4)], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .checksum_create_results
        .lock()
        .unwrap()
        .push_back(Some(ChecksumCreateChoice {
            format: ChecksumFormat::Sfv,
            mode: ChecksumCreateMode::PerFile,
        }));
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    assert_eq!(dialogs.checksum_create_calls.lock().unwrap().len(), 1);
    assert!(
        setup.state.ui.pending_create_checksum.is_empty(),
        "a job must not be submitted for a name that cannot be written"
    );
}

/// Create: in per-file mode, if there is a name containing `:` or `\` (`x:y.txt` on SFTP,
/// `a\b.txt` on GD / SFTP), the output name `<name>.sha256` does not become a name directly under
/// the output destination, so it is refused without submitting the job (#2664). Since this is
/// SHA-256, it is stopped by the output-name check, not by `unrepresentable_name` (the form
/// specific to SFV).
#[test]
fn create_checksum_refuses_per_file_for_names_that_cannot_name_the_output() {
    use crate::application::checksum_file::{ChecksumCreateMode, ChecksumFormat};
    use crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice;

    for name in ["x:y.txt", "a\\b.txt"] {
        let mut setup = TestSetup::new();
        enter_test_dir(&mut setup);
        attach_checked_items(&mut setup, vec![verify_file(name, 4)], &[0]);
        let dialogs = setup.attach_dialog_service();
        dialogs
            .checksum_create_results
            .lock()
            .unwrap()
            .push_back(Some(ChecksumCreateChoice {
                format: ChecksumFormat::Sha256,
                mode: ChecksumCreateMode::PerFile,
            }));
        setup.attach_job_manager();

        with_modal_pump(&mut setup.state, |s, w| {
            FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
        });

        assert_eq!(dialogs.checksum_create_calls.lock().unwrap().len(), 1);
        assert!(
            setup.state.ui.pending_create_checksum.is_empty(),
            "{name:?}: a job must not be submitted for input that cannot make an output name"
        );
    }
}

/// Create: if the name given in combined mode contains `:`, it is refused without submitting the
/// job (#2664). The job's `InvalidFileName` cannot state the reason.
#[test]
fn create_checksum_refuses_combined_name_that_is_not_a_plain_child() {
    use crate::application::checksum_file::{ChecksumCreateMode, ChecksumFormat};
    use crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice;

    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .checksum_create_results
        .lock()
        .unwrap()
        .push_back(Some(ChecksumCreateChoice {
            format: ChecksumFormat::Sha256,
            mode: ChecksumCreateMode::Combined {
                name: "a:b.sha256".to_string(),
            },
        }));
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    assert_eq!(dialogs.checksum_create_calls.lock().unwrap().len(), 1);
    assert!(
        setup.state.ui.pending_create_checksum.is_empty(),
        "a job must not be submitted for a name that does not become one directly under the output"
    );
}

/// Create: if an SFV is about to write a name containing `\` (possible on a remote FS), it is
/// refused without submitting the job (verification splits at `\` as a separator, so the file it
/// created itself could not be verified).
#[test]
fn create_checksum_refuses_sfv_for_names_with_backslash() {
    use crate::application::checksum_file::{ChecksumCreateMode, ChecksumFormat};
    use crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice;

    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    attach_checked_items(&mut setup, vec![verify_file("back\\slash.txt", 4)], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .checksum_create_results
        .lock()
        .unwrap()
        .push_back(Some(ChecksumCreateChoice {
            format: ChecksumFormat::Sfv,
            mode: ChecksumCreateMode::PerFile,
        }));
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    assert_eq!(dialogs.checksum_create_calls.lock().unwrap().len(), 1);
    assert!(
        setup.state.ui.pending_create_checksum.is_empty(),
        "a job must not be submitted for a name that cannot be written"
    );
}

/// Create: if the dialog is canceled, no job is started.
#[test]
fn create_checksum_cancelled_dialog_submits_nothing() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .checksum_create_results
        .lock()
        .unwrap()
        .push_back(None);
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    assert_eq!(dialogs.checksum_create_calls.lock().unwrap().len(), 1);
    assert!(setup.state.ui.pending_create_checksum.is_empty());
}

/// Create: if only folders and `..` are selected, the dialog is not shown.
#[test]
fn create_checksum_skips_folders_and_parent() {
    let mut setup = TestSetup::new();
    let parent = FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    attach_checked_items(&mut setup, vec![parent, verify_dir("sub")], &[0, 1]);
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CREATE_CHECKSUM as u32)
    });

    assert!(dialogs.checksum_create_calls.lock().unwrap().is_empty());
    assert!(setup.state.ui.pending_create_checksum.is_empty());
}

/// Create: in a location that cannot be written to, it is refused before the dialog is shown. Keys
/// in `[keybindings]` do not go through the dimming check, so the entry point has to block it. The
/// example is search results (a synthetic view).
#[test]
fn create_checksum_refuses_a_non_writable_location() {
    use crate::presentation::windows::window_state::ChecksumController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    assert!(
        ChecksumController::create_modal(&setup.state, 0).is_ok(),
        "control: a real folder is accepted"
    );
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_string(
            "search://C:/test_dir?q=a",
        ));
    assert!(ChecksumController::create_modal(&setup.state, 0).is_err());
}

/// Create: on an FS that cannot guarantee exclusive creation (SFTP / cloud equivalents), it is
/// refused before the dialog is shown.
#[test]
fn create_checksum_refuses_a_fs_without_exclusive_create() {
    use crate::presentation::windows::window_state::ChecksumController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    setup.fs.set_exclusive_create_support(false);
    assert!(ChecksumController::create_modal(&setup.state, 0).is_err());
}

/// Create: a selection that contains a file link is refused with the name attached (#2634).
/// Verification does not follow links, so a row that hashed the link target cannot be verified by
/// itself. Deduplication (a transparent reparse) is accepted as a real entity.
///
/// Fails when: the create side has no link check (everything is Ok) / the check uses attributes
/// only (the SFTP-style `Symlink` + attributes 0 is Ok) / even the transparent tag is refused
/// (deduplication gives Err).
#[test]
fn create_checksum_refuses_file_links() {
    use crate::presentation::windows::window_state::ChecksumController;

    crate::tests::i18n::init_i18n();
    let link = |name: &str, file_type: FileType, attributes: u32, tag: u32| {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
            file_type,
            3,
            None,
            attributes,
        )
        .with_reparse_tag(tag)
    };
    let cases = [
        (link("s.txt", FileType::Symlink, 0x420, 0xA000_000C), false),
        (link("sftp.txt", FileType::Symlink, 0, 0), false),
        (link("dedup.txt", FileType::File, 0x420, 0x8000_0013), true),
    ];
    for (item, accepted) in cases {
        let name = item.name.clone();
        let mut setup = TestSetup::new();
        attach_checked_items(&mut setup, vec![verify_file("a.bin", 3), item], &[0, 1]);
        let result = ChecksumController::create_modal(&setup.state, 0);
        assert_eq!(result.is_ok(), accepted, "{name}");
        // It must not be mixed up with other refusals (such as a location that cannot be written
        // to), and must attach the name of the link.
        if let Err(message) = result {
            assert_eq!(
                message,
                crate::fl!("toast-checksum-create-link", name = name.as_str()),
                "{name}"
            );
        }
    }
}

// ---- Text encoding and line-ending conversion (#1369) ----

/// Detection → dialog → conversion: the id starts the detection job, the detection result is passed
/// to the dialog, the conversion job runs with the dialog's confirmed values, and the original
/// bytes are written to `.bak` and the converted content to the original file.
///
/// Fails when: the completion of detection is not connected to the dialog / the dialog's
/// conversion source and target are not passed to the conversion job / the file is rewritten
/// without creating `.bak`.
#[test]
fn convert_text_analyze_then_dialog_submits_choice() {
    use crate::application::job_manager::file_op;
    use crate::application::preview::TextEncoding;
    use crate::application::text_convert::{EolTarget, TargetEncoding};
    use crate::presentation::dialogs::text_convert_dialog::TextConvertChoice;
    use crate::presentation::windows::window_state::TextConvertController;

    let sjis = encoding_rs::SHIFT_JIS.encode("日本語\r\n").0.into_owned();
    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    let path = std::path::PathBuf::from(r"C:\test_dir\a.txt");
    setup.fs.set_read_data(path.clone(), sjis.clone());
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", sjis.len() as u64), verify_dir("sub")],
        &[0, 1],
    );
    let dialogs = setup.attach_dialog_service();
    dialogs
        .text_convert_results
        .lock()
        .unwrap()
        .push_back(Some(TextConvertChoice {
            sources: vec![(0, TextEncoding::ShiftJis)],
            target: TargetEncoding::Utf8,
            eol: EolTarget::Lf,
            keep_backup: true,
        }));
    let (notifier, _rx) = setup.attach_job_manager_capturing();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CONVERT_TEXT as u32)
    });
    let job_id = *setup
        .state
        .ui
        .pending_analyze_text
        .keys()
        .next()
        .expect("a detection job should be submitted");
    notifier.wait_for_completion(file_op::ANALYZE_TEXT);
    let pending = setup.state.ui.pending_analyze_text.remove(&job_id).unwrap();

    with_modal_pump(&mut setup.state, |_, w| {
        TextConvertController::on_analyze_complete(w, pending)
    });

    let calls = dialogs.text_convert_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the conversion dialog should open once");
    assert_eq!(
        calls[0].rows.len(),
        1,
        "folders should be dropped from the targets"
    );
    assert_eq!(
        calls[0].rows[0].detection.encoding,
        Some(TextEncoding::ShiftJis)
    );
    assert_eq!(setup.state.ui.pending_convert_text.len(), 1);

    notifier.wait_for_completion(file_op::CONVERT_TEXT);
    assert_eq!(
        setup
            .fs
            .get_write_data(&std::path::PathBuf::from(r"C:\test_dir\a.txt.bak")),
        Some(sjis),
        "the original bytes should be written to .bak"
    );
    assert_eq!(
        setup.fs.get_write_data(&path),
        Some("日本語\n".as_bytes().to_vec()),
        "the converted content should be written to the original file"
    );
}

/// Conversion: if the dialog is canceled, no conversion job is started.
#[test]
fn convert_text_cancelled_dialog_submits_nothing() {
    use crate::application::job_manager::AnalyzedText;
    use crate::presentation::windows::window_state::{PendingAnalyzeText, TextConvertController};

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    dialogs.text_convert_results.lock().unwrap().push_back(None);
    setup.attach_job_manager();
    let analyzed = AnalyzedText {
        target: crate::application::file_hash::HashTarget {
            path: std::path::PathBuf::from(r"C:\test_dir\a.txt"),
            name: "a.txt".into(),
            size: 3,
        },
        detection: crate::application::text_convert::detect(
            b"abc",
            crate::application::preview::TextEncoding::ShiftJis,
        ),
        sample: b"abc".to_vec(),
        error: None,
    };
    let pending = PendingAnalyzeText {
        outcome: Arc::new(Mutex::new(vec![analyzed])),
        fs: setup.fs.clone(),
    };

    with_modal_pump(&mut setup.state, |_, w| {
        TextConvertController::on_analyze_complete(w, pending)
    });

    assert_eq!(dialogs.text_convert_calls.lock().unwrap().len(), 1);
    assert!(setup.state.ui.pending_convert_text.is_empty());
}

/// Conversion: in a location that is not a real folder (search results) or on an FS that cannot
/// create exclusively, it is refused before detection starts. Keys in `[keybindings]` do not go
/// through the dimming check, so the entry point has to block it.
#[test]
fn convert_text_refuses_non_physical_location() {
    use crate::presentation::windows::window_state::TextConvertController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 3)], &[0]);
    assert!(
        TextConvertController::analyze_targets(&setup.state, 0).is_ok(),
        "control: a real folder is accepted"
    );
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_string(
            "search://C:/test_dir?q=a",
        ));
    assert!(TextConvertController::analyze_targets(&setup.state, 0).is_err());

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 3)], &[0]);
    setup.fs.set_exclusive_create_support(false);
    assert!(TextConvertController::analyze_targets(&setup.state, 0).is_err());
}

/// Conversion: if only folders and `..` are selected, no detection job is started.
#[test]
fn convert_text_refuses_no_files() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_dir("sub")], &[0]);
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_CONVERT_TEXT as u32)
    });

    assert!(setup.state.ui.pending_analyze_text.is_empty());
    assert!(dialogs.text_convert_calls.lock().unwrap().is_empty());
}

/// Verification: the id reaches the controller, the job resolves relative to the current location,
/// and is registered in the completion wait.
#[test]
fn verify_checksum_submits_a_job_resolving_against_the_current_folder() {
    use crate::application::checksum_file::ChecksumVerdict;

    let mut setup = TestSetup::new();
    enter_test_dir(&mut setup);
    setup.fs.set_read_data(
        std::path::PathBuf::from(r"C:\test_dir\sums.sha256"),
        b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *missing.bin\n".to_vec(),
    );
    attach_checked_items(&mut setup, vec![verify_file("sums.sha256", 80)], &[0]);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_TOOLS_VERIFY_CHECKSUM as u32,
    );
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    let outcome = setup
        .state
        .ui
        .pending_verify_checksum
        .values()
        .next()
        .expect("the wait info of the verification job should be registered")
        .outcome
        .clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::VERIFY_CHECKSUMS);

    let outcome = outcome.lock().unwrap().clone();
    assert_eq!(outcome.rows.len(), 1);
    assert_eq!(outcome.rows[0].raw_path, "missing.bin");
    assert_eq!(outcome.rows[0].verdict, ChecksumVerdict::Missing);
}

/// Verification: in search results the reference folder is not determined, so it is refused (no
/// job is started).
#[test]
fn verify_checksum_refuses_a_synthetic_view() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("sums.sha256", 80)], &[0]);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_string(
            "search://C:/test_dir?q=a",
        ));
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    FileOpsHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_TOOLS_VERIFY_CHECKSUM as u32,
    );
    assert!(setup.state.ui.pending_verify_checksum.is_empty());
}

/// Verification: when it completes, what was collected is passed to the result dialog as it is. If
/// empty, it is not shown.
#[test]
fn verify_checksum_shows_results_after_completion() {
    use crate::application::checksum_file::{
        ChecksumVerdict, ChecksumVerifyOutcome, ChecksumVerifyRow,
    };
    use crate::application::file_hash::HashAlgorithm;
    use crate::presentation::windows::window_state::{ChecksumController, PendingVerifyChecksum};

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let filled = ChecksumVerifyOutcome {
        rows: vec![ChecksumVerifyRow {
            source_name: "sums.sha256".to_string(),
            line_no: 1,
            raw_path: "a.bin".to_string(),
            algorithm: HashAlgorithm::Sha256,
            verdict: ChecksumVerdict::Match,
        }],
        sources: vec![],
    };
    let pending = PendingVerifyChecksum {
        outcome: Arc::new(Mutex::new(filled.clone())),
    };
    with_modal_pump(&mut setup.state, |_, w| {
        ChecksumController::on_verify_complete(w, pending)
    });
    assert_eq!(*dialogs.checksum_verify_calls.lock().unwrap(), vec![filled]);

    let empty = PendingVerifyChecksum {
        outcome: Arc::new(Mutex::new(ChecksumVerifyOutcome::default())),
    };
    with_modal_pump(&mut setup.state, |_, w| {
        ChecksumController::on_verify_complete(w, empty)
    });
    assert_eq!(
        dialogs.checksum_verify_calls.lock().unwrap().len(),
        1,
        "the dialog must not open when there is no result"
    );
}

// ---- Duplicate file search (#879) ----

use crate::application::duplicate_finder::{DuplicateCandidate, DuplicateGroup, DuplicateScan};
use crate::presentation::windows::window_state::{DuplicateFinderController, PendingDuplicateScan};

fn duplicate_scan_with_one_group() -> DuplicateScan {
    let file = |name: &str| DuplicateCandidate {
        path: std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
        name: name.to_string(),
        size: 3,
        modified: None,
        location: String::new(),
        source: 0,
        is_reference: false,
    };
    DuplicateScan {
        groups: vec![DuplicateGroup {
            files: vec![file("a.bin"), file("b.bin")],
            size: 3,
            hex: "aa".into(),
        }],
        ..Default::default()
    }
}

use crate::application::duplicate_finder::DuplicateMode;
use crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions;

fn all_options(filter: &str) -> DuplicateOptions {
    DuplicateOptions {
        mode: DuplicateMode::All,
        filter_text: filter.to_string(),
    }
}

/// Runs "Find Duplicates" and dispatches the post of the options dialog (the same route as the
/// product).
fn invoke_find_duplicates(setup: &mut TestSetup) {
    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_FIND_DUPLICATES as u32)
    });
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
}

fn pending_heading(setup: &TestSetup) -> String {
    setup
        .state
        .ui
        .pending_duplicate_scan
        .values()
        .next()
        .expect("the wait info of the scan job should be registered")
        .heading
        .clone()
}

/// With no selection, it searches under the current folder. **No selection is needed**, which is
/// the difference from file verification (#643).
#[test]
fn find_duplicates_scans_the_current_folder_when_nothing_is_selected() {
    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();

    invoke_find_duplicates(&mut setup);

    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = current.address_bar_path())
    );
}

/// If exactly 1 folder is selected, it becomes the origin.
#[test]
fn find_duplicates_uses_a_single_selected_folder_as_the_root() {
    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_dir("sub")], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();

    invoke_find_duplicates(&mut setup);

    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = r"C:\test_dir\sub"),
    );
    let requests = dialogs.duplicate_options_requests.lock().unwrap();
    assert_eq!(
        requests[0].root_labels,
        vec![r"C:\test_dir\sub".to_string()]
    );
}

/// **When 2 or more folders are selected, all the selected folders become origins.**
/// (It does not fall back to the current folder. The scan side handles not counting the same file
/// twice even for a nested selection.)
#[test]
fn find_duplicates_uses_every_selected_folder_as_a_root() {
    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_dir("sub"), verify_dir("sub2")],
        &[0, 1],
    );
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();

    invoke_find_duplicates(&mut setup);

    assert_eq!(
        pending_heading(&setup),
        crate::fl!(
            "duplicate-root",
            path = r"C:\test_dir\sub; C:\test_dir\sub2"
        ),
        "all the selected folders should become origins"
    );
}

/// `..` is not an origin (the same entry guard as #1113 / #643). The `FileItem` of `..` has the
/// parent folder itself as its path, so letting it through would scan **outside the current
/// folder**.
#[test]
fn find_duplicates_ignores_the_parent_dir_entry() {
    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let parent = FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    attach_checked_items(&mut setup, vec![parent], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();

    invoke_find_duplicates(&mut setup);

    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = current.address_bar_path()),
        "`..` must not become an origin"
    );
}

/// When several folders are selected, link folders (junctions, directory symlinks) do not become
/// origins. If both `A` and a junction `J` pointing at `A` were origins, `A\x` and `J\x` would be
/// paired as "duplicates" of the same real entity, and deleting would remove the only real entity.
/// When only one is selected, it is followed as before.
///
/// Fails when: the link exclusion of `choose_roots` is removed (links remain in the heading and in
/// the origin display of the confirmation dialog).
#[test]
fn find_duplicates_skips_link_folders_among_multiple_roots() {
    crate::tests::i18n::init_i18n();
    let link_dir = |name: &str| {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
            FileType::Directory,
            0,
            None,
            0x400 | 0x10,
        )
    };

    // 2 selected (ordinary + junction): the junction is dropped.
    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_dir("real"), link_dir("junc")],
        &[0, 1],
    );
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();
    invoke_find_duplicates(&mut setup);
    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = r"C:\test_dir\real"),
        "a link folder must not become an origin in a multi-selection"
    );
    assert_eq!(
        dialogs.duplicate_options_requests.lock().unwrap()[0].root_labels,
        vec![r"C:\test_dir\real".to_string()],
        "the dialog's origin display is also the list after dropping"
    );

    // A multi-selection of only links: if nothing remains, the single current folder.
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![link_dir("j1"), link_dir("j2")], &[0, 1]);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();
    invoke_find_duplicates(&mut setup);
    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = current.address_bar_path())
    );

    // A junction selected alone may be followed (no self-pairing occurs).
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![link_dir("junc")], &[0]);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    setup.attach_job_manager();
    invoke_find_duplicates(&mut setup);
    assert_eq!(
        pending_heading(&setup),
        crate::fl!("duplicate-root", path = r"C:\test_dir\junc")
    );
}

/// A link file is not used as the reference. If a link and a real entity were paired and the real
/// entity deleted, the link would be left dangling.
///
/// Fails when: the `is_link` exclusion of reference candidates is removed (links remain in
/// `reference_names`).
#[test]
fn find_duplicates_skips_link_files_as_references() {
    crate::tests::i18n::init_i18n();
    let (mut setup, _other_fs, dialogs) = setup_reference_panes();
    setup.attach_job_manager();
    let file = |name: &str, file_type: FileType, attributes: u32| {
        let path = std::path::PathBuf::from(format!(r"C:\test_dir\{name}"));
        setup.fs.set_read_data(path.clone(), b"abc".to_vec());
        FileItem::new(name.to_string(), path, file_type, 3, None, attributes)
    };
    let items = vec![
        file("a.bin", FileType::File, 0),
        file("sym.bin", FileType::Symlink, 0),
        file("ref_point.bin", FileType::File, 0x400),
    ];
    attach_checked_items(&mut setup, items, &[0, 1, 2]);
    dialogs.push_duplicate_options_result(Some(DuplicateOptions {
        mode: DuplicateMode::Reference,
        filter_text: String::new(),
    }));

    invoke_find_duplicates(&mut setup);

    let requests = dialogs.duplicate_options_requests.lock().unwrap();
    assert_eq!(requests[0].reference_names, vec!["a.bin".to_string()]);
}

/// On cancel, nothing is submitted.
#[test]
fn find_duplicates_cancel_options_submits_nothing() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(None);
    setup.attach_job_manager();

    invoke_find_duplicates(&mut setup);

    assert_eq!(dialogs.duplicate_options_requests.lock().unwrap().len(), 1);
    assert!(
        setup.state.ui.pending_duplicate_scan.is_empty(),
        "a scan must not be submitted on cancel"
    );
    assert!(setup.state.ui.ui_components.duplicate_options.is_none());
}

/// A state with 2 panes (the opposite pane is `C:\other_dir` on another FS) in which the own pane's
/// file `a.bin` is selected. The opposite pane holds `dup.bin` with the same content and
/// `other.bin` with different content.
fn setup_reference_panes() -> (TestSetup, Arc<MockFileSystem>, Arc<MockDialogService>) {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\other_dir");
    let a = std::path::PathBuf::from(r"C:\test_dir\a.bin");
    setup.fs.set_read_data(a.clone(), b"abc".to_vec());
    attach_checked_items(
        &mut setup,
        vec![FileItem::new(
            "a.bin".to_string(),
            a,
            FileType::File,
            3,
            None,
            0,
        )],
        &[0],
    );
    let other_fs = Arc::new(MockFileSystem::new(vec!["C:\\other_dir"]));
    let listing: Vec<FileItem> = [("dup.bin", &b"abc"[..]), ("other.bin", &b"xyz"[..])]
        .iter()
        .map(|(name, data)| {
            let path = std::path::PathBuf::from(format!(r"C:\other_dir\{name}"));
            other_fs.set_read_data(path.clone(), data.to_vec());
            FileItem::new(name.to_string(), path, FileType::File, 3, None, 0)
        })
        .collect();
    other_fs.set_directory_listing(std::path::PathBuf::from(r"C:\other_dir"), listing);
    setup.state.ui.pane_manager.panes[1]
        .active_tab_mut()
        .navigator
        .set_current_fs_for_test(other_fs.clone());
    let dialogs = setup.attach_dialog_service();
    (setup, other_fs, dialogs)
}

/// Reference mode: looks for duplicates of the file selected in the own pane in the **opposite
/// pane**. The FS to delete from is also the opposite pane's.
#[test]
fn find_duplicates_reference_mode_searches_the_other_pane() {
    crate::tests::i18n::init_i18n();
    let (mut setup, other_fs, dialogs) = setup_reference_panes();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_duplicate_options_result(Some(DuplicateOptions {
        mode: DuplicateMode::Reference,
        filter_text: String::new(),
    }));

    invoke_find_duplicates(&mut setup);

    {
        let requests = dialogs.duplicate_options_requests.lock().unwrap();
        assert_eq!(requests[0].reference_names, vec!["a.bin".to_string()]);
        assert_eq!(
            requests[0].reference_search_root.as_deref(),
            Some(r"C:\other_dir")
        );
    }
    let pending = setup
        .state
        .ui
        .pending_duplicate_scan
        .values()
        .next()
        .expect("the wait info of the scan job should be registered");
    let other_dyn: Arc<dyn crate::domain::FileSystem> = other_fs;
    assert!(
        Arc::ptr_eq(&pending.fs, &other_dyn),
        "the delete destination should be the FS of the search target (the opposite pane)"
    );
    assert_eq!(
        pending.heading,
        crate::fl!(
            "duplicate-root-reference",
            count = 1,
            path = r"C:\other_dir"
        )
    );
    let collected = pending.collected.clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::FIND_DUPLICATES);

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        scan.groups.len(),
        1,
        "1 group containing the reference should appear: {scan:?}"
    );
    let files = &scan.groups[0].files;
    assert_eq!(
        files
            .iter()
            .map(|f| (f.name.as_str(), f.is_reference))
            .collect::<Vec<_>>(),
        vec![("a.bin", true), ("dup.bin", false)]
    );
}

/// The confirmed search method and filter become the initial values of the next request.
#[test]
fn find_duplicates_remembers_filter_and_mode() {
    crate::tests::i18n::init_i18n();
    let (mut setup, _other_fs, dialogs) = setup_reference_panes();
    setup.attach_job_manager();
    dialogs.push_duplicate_options_result(Some(DuplicateOptions {
        mode: DuplicateMode::Reference,
        filter_text: "*.bin".to_string(),
    }));
    dialogs.push_duplicate_options_result(None);

    invoke_find_duplicates(&mut setup);
    invoke_find_duplicates(&mut setup);

    let requests = dialogs.duplicate_options_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].initial_mode, DuplicateMode::All);
    assert_eq!(requests[0].initial_filter, "");
    assert_eq!(requests[1].initial_mode, DuplicateMode::Reference);
    assert_eq!(requests[1].initial_filter, "*.bin");
}

/// The filter string takes effect on the scan (with `*.txt`, a `.bin` group does not appear even
/// if its content matches).
#[test]
fn find_duplicates_filter_is_applied() {
    let mut setup = TestSetup::new();
    let dir = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .to_fs_path();
    let items: Vec<FileItem> = [
        ("a.txt", &b"abc"[..]),
        ("b.txt", &b"abc"[..]),
        ("c.bin", &b"xyz"[..]),
        ("d.bin", &b"xyz"[..]),
    ]
    .iter()
    .map(|(name, data)| {
        let path = dir.join(name);
        setup.fs.set_read_data(path.clone(), data.to_vec());
        FileItem::new(name.to_string(), path, FileType::File, 3, None, 0)
    })
    .collect();
    setup.fs.set_directory_listing(dir.clone(), items);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("*.txt")));
    let (notifier, _rx) = setup.attach_job_manager_capturing();

    invoke_find_duplicates(&mut setup);
    let collected = setup
        .state
        .ui
        .pending_duplicate_scan
        .values()
        .next()
        .expect("the wait info of the scan job should be registered")
        .collected
        .clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::FIND_DUPLICATES);

    let scan = collected.lock().unwrap().clone();
    let names: Vec<&str> = scan
        .groups
        .iter()
        .flat_map(|g| g.files.iter().map(|f| f.name.as_str()))
        .collect();
    assert_eq!(
        names,
        vec!["a.txt", "b.txt"],
        "the filter should take effect: {scan:?}"
    );
}

// ─── File type summary (#1467) ───────────────────────────────────────────

use crate::presentation::windows::main_window::app_message::ModalDialogKind;

fn summary_of(kind: &ModalDialogKind) -> &crate::application::file_type_summary::FileTypeSummary {
    match kind {
        ModalDialogKind::FileTypeSummary { all, .. } => all,
        _ => panic!("not the material of the file type summary"),
    }
}

fn selected_of(
    kind: &ModalDialogKind,
) -> Option<&crate::application::file_type_summary::FileTypeSummary> {
    match kind {
        ModalDialogKind::FileTypeSummary { selected, .. } => selected.as_deref(),
        _ => panic!("not the material of the file type summary"),
    }
}

/// Counts the listing and, if there are checks, includes the checked portion as well.
///
/// The dispatch target cannot be driven from the scaffold (it runs `run_modal_loop` in its own
/// window), so the test pins down the post's material on the side that builds it (the module
/// comment of `crate::tests::modal_pump`).
#[test]
fn file_type_summary_carries_both_the_listing_and_the_selection() {
    use crate::application::file_type_summary::SummaryKey;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![
            verify_dir("sub"),
            verify_file("a.txt", 10),
            verify_file("b.txt", 20),
            verify_file("c.zip", 100),
        ],
        // A state in which `c.zip` is checked.
        &[3],
    );

    let kind = FileOpsHandler::file_type_summary_modal(&setup.state, 0)
        .expect("there are countable items, so the material should be built");

    let all = summary_of(&kind);
    assert_eq!(
        all.total_count, 4,
        "folders are counted in the item count too"
    );
    assert_eq!(
        all.total_size, 130,
        "the size of folders is not included in the total"
    );
    assert_eq!(
        all.rows.first().map(|r| &r.key),
        Some(&SummaryKey::Folder),
        "the folder row comes first"
    );

    let selected = selected_of(&kind).expect("there are checks, so it should be included");
    assert_eq!(selected.total_count, 1);
    assert_eq!(selected.total_size, 100, "only c.zip is selected");
}

/// **The highlight (i.e. the cursor row) is not counted as a "selection".**
///
/// Like the real view, this mock places the highlight on the first row when the listing is
/// replaced (`select_single(0)` in `ItemListView::set_model`). The arrow keys' `move_to(_, false)`
/// is also `select_single`, so one highlight is always set. If it were counted as a selection,
/// "selected items only" would by default be a table of just the cursor row, and the main purpose
/// of this feature (a breakdown of where you are now) could not be seen without clearing the
/// checks every time (PR #1974 review finding).
#[test]
fn file_type_summary_ignores_the_cursor_row_highlight() {
    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", 10), verify_file("b.zip", 20)],
        // Zero checks. The highlight stays where `set_model` put it, on the first row.
        &[],
    );

    let kind =
        FileOpsHandler::file_type_summary_modal(&setup.state, 0).expect("the material is built");

    assert!(
        selected_of(&kind).is_none(),
        "the selection side is set although there is not a single check (the highlight is counted)"
    );
}

/// The items selected with `Space` (checks) become the target.
///
/// After setting a check, `Space` advances only the cursor to the next row, so **the highlight
/// stays on a row that is not checked**. In an implementation that counts the highlight, none of
/// the 2 selected items would be included.
#[test]
fn file_type_summary_counts_every_checked_item() {
    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![
            verify_file("a.txt", 10),
            verify_file("b.txt", 20),
            verify_file("c.zip", 100),
        ],
        &[0, 1],
    );

    let selected = FileOpsHandler::file_type_summary_modal(&setup.state, 0)
        .as_ref()
        .and_then(selected_of)
        .cloned()
        .expect("there are checks, so it should be included");

    assert_eq!(selected.total_count, 2);
    assert_eq!(
        selected.total_size, 30,
        "only the 2 checked items are counted"
    );
}

/// If there is nothing to count, the material is not built (i.e. it replies with a toast without
/// opening). Showing an empty table would be an operation that can only be closed.
#[test]
fn file_type_summary_opens_nothing_for_an_empty_listing() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![], &[]);

    assert!(FileOpsHandler::file_type_summary_modal(&setup.state, 0).is_none());
}

/// A listing with only `..` is also on the "nothing to count" side (`..` is included in neither the
/// count nor the size).
#[test]
fn file_type_summary_does_not_count_the_parent_dir_entry() {
    let mut setup = TestSetup::new();
    let parent = FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    attach_checked_items(&mut setup, vec![parent], &[0]);

    assert!(
        FileOpsHandler::file_type_summary_modal(&setup.state, 0).is_none(),
        "showing a table for a listing of only `..` would make every number 0"
    );
}

/// The menu / palette id reaches this entry point and is consumed (a guard against the "nothing
/// happens when pressed" of #1183).
#[test]
fn file_type_summary_is_reached_from_the_command_id() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 10)], &[]);
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_TOOLS_FILE_TYPE_SUMMARY as u32,
    );

    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
}

/// Extracts the target rows and the description of the target from the post material of the list
/// export (#1366).
fn export_request_of(
    kind: ModalDialogKind,
) -> crate::presentation::windows::window_state::list_export_controller::ExportRequest {
    match kind {
        ModalDialogKind::ExportList { request } => *request,
        _ => panic!("something other than ExportList was built"),
    }
}

fn export_names(
    request: &crate::presentation::windows::window_state::list_export_controller::ExportRequest,
) -> Vec<&str> {
    request
        .targets
        .iter()
        .map(|t| t.item.name.as_str())
        .collect()
}

/// **With no checks, every displayed row is exported. The highlight (i.e. the cursor row) is not
/// counted as a selection.**
///
/// Like the real view, the mock places the highlight on the first row when the listing is
/// replaced. In an implementation that looks at the highlight, pressing it with nothing selected
/// would by default produce a file of just the cursor row (the same trap as #1467).
#[test]
fn export_list_takes_every_row_when_nothing_is_checked() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![
            verify_dir("sub"),
            verify_file("a.txt", 10),
            verify_file("b.txt", 20),
        ],
        &[],
    );

    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );

    assert_eq!(export_names(&request), vec!["sub", "a.txt", "b.txt"]);
    assert!(
        !request.dialog.from_checked,
        "all rows do not claim to come from checks"
    );
    assert_eq!(request.dialog.item_count, 3);
}

/// If there are checks, only the checked rows are exported, in display order.
#[test]
fn export_list_takes_only_the_checked_rows() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![
            verify_file("a.txt", 10),
            verify_file("b.txt", 20),
            verify_file("c.txt", 30),
        ],
        // They must line up in display order, not in the order the checks were set.
        &[2, 0],
    );

    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );

    assert_eq!(export_names(&request), vec!["a.txt", "c.txt"]);
    assert!(request.dialog.from_checked);
}

/// `..` is not exported either way. A listing of only `..` is on the "nothing to export" side.
#[test]
fn export_list_never_writes_the_parent_dir_entry() {
    use crate::presentation::windows::window_state::ListExportController;

    let parent = FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    );
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![parent.clone()], &[0]);
    assert!(
        ListExportController::export_modal(&mut setup.state, 0).is_none(),
        "there is nothing to export with only `..`"
    );

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![parent, verify_file("a.txt", 1)], &[]);
    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );
    assert_eq!(export_names(&request), vec!["a.txt"]);
}

/// For an empty listing the material is not built (i.e. it replies with a toast without opening).
#[test]
fn export_list_opens_nothing_for_an_empty_listing() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![], &[]);

    assert!(ListExportController::export_modal(&mut setup.state, 0).is_none());
}

/// In an ordinary listing, only folders get the means to descend (the pane's FS and the item's
/// path), and the path column becomes the item's real path.
#[test]
fn export_list_gives_folders_a_descent_source_in_a_normal_listing() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_dir("sub"), verify_file("a.txt", 10)],
        &[],
    );

    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );

    assert!(request.dialog.has_dirs);
    assert_eq!(
        request.dialog.recursion,
        crate::presentation::dialogs::export_list_dialog::Recursion::Available
    );
    let dir = &request.targets[0];
    assert_eq!(
        dir.source.as_ref().map(|(_, p)| p.clone()),
        Some(std::path::PathBuf::from(r"C:\test_dir\sub")),
        "folders should get the means to descend"
    );
    assert!(request.targets[1].source.is_none(), "files get none");
    assert_eq!(
        crate::presentation::windows::window_state::list_export_controller::display_path(
            &dir.location,
            &dir.item,
        ),
        r"C:\test_dir\sub",
        "the path column is the same real path as copying the path to the clipboard"
    );
}

/// Dispatch target: if the options are closed, it does not proceed to choosing the save
/// destination and submits nothing.
#[test]
fn export_list_cancelled_options_neither_asks_for_a_path_nor_submits() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 10)], &[]);
    dialogs.export_list_results.lock().unwrap().push_back(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_EXPORT_LIST as u32)
    });

    assert_eq!(
        dialogs.export_list_calls.lock().unwrap().len(),
        1,
        "the options dialog should open"
    );
    assert!(
        dialogs.export_path_calls.lock().unwrap().is_empty(),
        "the save destination must not be asked for after closing"
    );
    assert!(setup.state.ui.pending_export_list.is_empty());
}

/// Dispatch target: if the choice of the save destination is closed, nothing is submitted. The
/// save destination is asked for in the chosen format.
#[test]
fn export_list_cancelled_save_dialog_submits_nothing() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 10)], &[]);
    let tsv = crate::application::list_export::ExportOptions {
        format: crate::application::list_export::ExportFormat::Tsv,
        ..Default::default()
    };
    dialogs
        .export_list_results
        .lock()
        .unwrap()
        .push_back(Some(tsv));
    dialogs.export_path_results.lock().unwrap().push_back(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_EXPORT_LIST as u32)
    });

    assert_eq!(
        *dialogs.export_path_calls.lock().unwrap(),
        vec![crate::application::list_export::ExportFormat::Tsv],
        "the save destination should be asked for in the chosen format"
    );
    assert!(setup.state.ui.pending_export_list.is_empty());
}

/// Dispatch target: when both are confirmed, the export is submitted with the target at the time of
/// the press.
#[test]
fn export_list_confirmed_dialogs_submit_the_job() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", 10), verify_file("b.txt", 20)],
        &[1],
    );
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    dialogs.export_list_results.lock().unwrap().push_back(Some(
        crate::application::list_export::ExportOptions::default(),
    ));
    dialogs
        .export_path_results
        .lock()
        .unwrap()
        .push_back(Some(dest.clone()));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_EXPORT_LIST as u32)
    });

    let calls = dialogs.export_list_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].from_checked);
    assert_eq!(
        calls[0].item_count, 1,
        "only the 1 checked item is the target"
    );
    assert_eq!(
        setup.state.ui.pending_export_list.len(),
        1,
        "the catcher drawn on completion should be noted"
    );
    notifier.wait_for_completion(crate::application::job_manager::file_op::EXPORT_LIST);
    let text = std::fs::read_to_string(&dest).expect("it should have been written out");
    assert!(
        text.contains("b.txt") && !text.contains("a.txt"),
        "{text:?}"
    );
}

/// For a target with no folders `has_dirs` is false (the dialog makes recursion unselectable).
#[test]
fn export_list_reports_no_folders_when_only_files_are_targeted() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_dir("sub"), verify_file("a.txt", 10)],
        &[1],
    );

    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );

    assert!(!request.dialog.has_dirs);
}

/// The menu / palette id reaches this entry point and is consumed.
#[test]
fn export_list_is_reached_from_the_command_id() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 10)], &[]);
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_EXPORT_LIST as u32);

    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
}

/// When submitted with the confirmed settings, the job runs, a file is created at the export
/// destination, and the catcher drawn on completion is noted.
#[test]
fn export_list_submit_runs_the_job_and_writes_the_file() {
    use crate::application::list_export::{ExportColumn, ExportOptions};
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", 10), verify_file("b.txt", 20)],
        &[],
    );
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("the material is built"),
    );
    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let options = ExportOptions {
        bom: false,
        columns: vec![ExportColumn::Name, ExportColumn::Size],
        ..ExportOptions::default()
    };

    let id = ListExportController::submit(&mut setup.state, request, options, dest.clone())
        .expect("it should be submitted");
    assert!(
        setup.state.ui.pending_export_list.contains_key(&id),
        "the catcher drawn on completion should be noted"
    );
    notifier.wait_for_completion(crate::application::job_manager::file_op::EXPORT_LIST);

    let text = std::fs::read_to_string(&dest).expect("it should have been written out");
    let rows: Vec<&str> = text.split("\r\n").skip(1).collect();
    assert_eq!(rows, vec!["a.txt,10", "b.txt,20", ""]);
}

/// The job actually runs from the id dispatch, and duplicates are collected.
#[test]
fn find_duplicates_runs_the_scan_and_collects_groups() {
    let mut setup = TestSetup::new();
    // The origin of the scan is the pane's current folder. If the items' paths are not aligned to
    // it, the enumeration comes back empty and "no duplicates appear" cannot be told apart from
    // "the origin is different".
    let dir = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .to_fs_path();
    let items: Vec<FileItem> = ["a.bin", "b.bin"]
        .iter()
        .map(|name| {
            let path = dir.join(name);
            setup.fs.set_read_data(path.clone(), b"abc".to_vec());
            FileItem::new(name.to_string(), path, FileType::File, 3, None, 0)
        })
        .collect();
    setup.fs.set_directory_listing(dir.clone(), items);
    let dialogs = setup.attach_dialog_service();
    dialogs.push_duplicate_options_result(Some(all_options("")));
    let (notifier, _rx) = setup.attach_job_manager_capturing();

    invoke_find_duplicates(&mut setup);
    let collected = setup
        .state
        .ui
        .pending_duplicate_scan
        .values()
        .next()
        .expect("the wait info of the scan job should be registered")
        .collected
        .clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::FIND_DUPLICATES);

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        scan.groups.len(),
        1,
        "a group with matching content should appear: {scan:?}"
    );
    assert_eq!(
        scan.groups[0]
            .files
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.bin", "b.bin"]
    );
}

/// When the scan finishes, what was collected is passed to the result dialog as it is.
#[test]
fn duplicate_scan_shows_the_collected_groups() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let pending = PendingDuplicateScan {
        collected: Arc::new(Mutex::new(duplicate_scan_with_one_group())),
        heading: String::new(),
        fs: setup.fs.clone(),
    };

    with_modal_pump(&mut setup.state, |_, w| {
        DuplicateFinderController::on_scan_complete(w, pending)
    });

    let shown = dialogs.duplicate_scan.lock().unwrap().clone();
    assert_eq!(shown, Some(duplicate_scan_with_one_group()));
}

/// With zero duplicates and **nothing that could not be read**, the dialog is not shown (it would
/// be an empty table that can only be closed).
#[test]
fn duplicate_scan_reports_a_clean_empty_result_without_a_dialog() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let pending = PendingDuplicateScan {
        collected: Arc::new(Mutex::new(DuplicateScan::default())),
        heading: String::new(),
        fs: setup.fs.clone(),
    };

    with_modal_pump(&mut setup.state, |_, w| {
        DuplicateFinderController::on_scan_complete(w, pending)
    });

    assert!(
        dialogs.duplicate_scan.lock().unwrap().is_none(),
        "the dialog must not open when there are no duplicates"
    );
}

/// **If there was anything that could not be read, the dialog is shown even with zero
/// duplicates.**
///
/// The scan is incomplete by that much, and "No duplicate files were found" would mislead (the same
/// judgment as #940 / #643).
#[test]
fn duplicate_scan_still_opens_the_dialog_when_something_could_not_be_read() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let scan = DuplicateScan {
        unreadable_dirs: 1,
        ..Default::default()
    };
    let pending = PendingDuplicateScan {
        collected: Arc::new(Mutex::new(scan.clone())),
        heading: String::new(),
        fs: setup.fs.clone(),
    };

    with_modal_pump(&mut setup.state, |_, w| {
        DuplicateFinderController::on_scan_complete(w, pending)
    });

    assert_eq!(
        dialogs.duplicate_scan.lock().unwrap().clone(),
        Some(scan),
        "it must tell that there were branches that could not be read"
    );
}

/// The chosen files are passed to the existing delete route and deleted on **the FS used at scan
/// time**.
///
/// If the FS were looked up again from the active pane, then when the pane had moved to another
/// location (another FS) during the scan, the delete would be issued there. Here the FS used at
/// scan time is made a separate instance from the pane's, to confirm that it is not looked up
/// again.
#[test]
fn duplicate_scan_deletes_through_the_scanned_file_system() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    // The FS used for the scan. A separate instance from the pane's current FS (`setup.fs`).
    let scanned_fs = Arc::new(MockFileSystem::new(vec!["C:\\test_dir"]));
    let targets = vec![(
        std::path::PathBuf::from(r"C:\test_dir\b.bin"),
        "b.bin".to_string(),
    )];
    dialogs.push_duplicate_result(Some(targets.clone()));
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);

    let pending = PendingDuplicateScan {
        collected: Arc::new(Mutex::new(duplicate_scan_with_one_group())),
        heading: String::new(),
        fs: scanned_fs.clone(),
    };
    with_modal_pump(&mut setup.state, |_, w| {
        DuplicateFinderController::on_scan_complete(w, pending)
    });
    notifier.wait_for_completion(crate::application::job_manager::file_op::DELETE_ITEMS);

    assert_eq!(
        *dialogs.delete_confirm_names.lock().unwrap(),
        vec!["b.bin".to_string()],
        "the delete should go through the confirmation dialog (not rebuilt on this screen)"
    );
    assert!(
        scanned_fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(paths) if paths == &vec![std::path::PathBuf::from(r"C:\test_dir\b.bin")]
        )),
        "the delete should target the scanned FS: {:?}",
        scanned_fs.get_calls()
    );
    assert!(
        !setup
            .fs
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "it must not be looked up again from the active pane's FS: {:?}",
        setup.fs.get_calls()
    );
}

/// If the dialog is merely closed, nothing is deleted.
#[test]
fn duplicate_scan_deletes_nothing_when_the_dialog_is_closed() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    dialogs.push_duplicate_result(None);

    let pending = PendingDuplicateScan {
        collected: Arc::new(Mutex::new(duplicate_scan_with_one_group())),
        heading: String::new(),
        fs: setup.fs.clone(),
    };
    with_modal_pump(&mut setup.state, |_, w| {
        DuplicateFinderController::on_scan_complete(w, pending)
    });

    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "merely closing must not proceed to the delete confirmation"
    );
}

// ---- `..` (ParentDir) is not an operation target (#1274) ----
//
// The exclusion itself is covered by the unit tests of `Pane::get_selected_file_items`. Here we
// check that `..` is dropped on the real route "command id → handler → dialog". #1274 was a bug
// where **guards were placed at each entry point, so the compress and rename dialogs leaked**, so
// the 2 that leaked are checked from the command id.

/// Installs a listing in the active pane and makes `focused` the focus row (no checks are set).
///
/// This is exactly the state right after opening a folder. Because of the rule that falls back to
/// the focus row when there are 0 checks, merely having the cursor on `..` can make it a target of
/// a file operation. The return value is the view's call log. It is used to observe `set_focus`
/// (i.e. whether `restore_focus` was reached).
fn attach_focused_item(
    setup: &mut TestSetup,
    items: Vec<FileItem>,
    focused: i32,
) -> Arc<Mutex<Vec<String>>> {
    let view = crate::tests::mocks::MockListView::new();
    let calls = view.calls.clone();
    view.set_model(Box::new(FileItemModel::new(items)));
    *view.selected_index.lock().unwrap() = Some(focused);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
    calls
}

/// The `FileItem` of `..`. As in the implementation (the synthesis in `local_filesystem/query.rs`),
/// **its path is the parent folder itself** — if it were the relative path `..`, a failure to drop
/// it would look harmless.
fn parent_dir_of_test_dir() -> FileItem {
    FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    )
}

fn test_dir_file(name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        std::path::PathBuf::from(format!(r"C:\test_dir\{name}")),
        FileType::File,
        0,
        None,
        0,
    )
}

/// If the cursor is merely on `..`, the compress dialog is not opened (the core of #1274).
///
/// When it went through, the default name became `...zip`, and running it as is put **everything
/// under the parent folder** into the archive. The dialog is the observation point because it is
/// the first place where "the target is settled".
#[test]
fn compress_ignores_the_parent_dir_entry() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
    );
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FILE_COMPRESS as u32);
    assert_eq!(res, Some(LRESULT(0)), "the command should be consumed here");
    assert!(
        dialogs.compress_calls.lock().unwrap().is_empty(),
        "the compress dialog must not be opened for `..`: {:?}",
        dialogs.compress_calls.lock().unwrap()
    );
}

/// Control: if the cursor is on an ordinary file (even with 0 checks), compression works as
/// before.
///
/// This goes red if the exclusion is too broad and "killed the fallback to the focus row along
/// with it".
#[test]
fn compress_uses_the_focused_file_when_nothing_is_checked() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        1,
    );
    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_FILE_COMPRESS as u32)
    });

    let calls = dialogs.compress_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the compress dialog should open once");
    assert_eq!(
        calls[0].0, "a.zip",
        "the default name is made from the stem of the selected file"
    );
}

// ---- `..` under the cursor is not a command target either (#3049) ----
//
// #1274 dropped `..` from what the handlers receive but left `has_target` true, so delete, copy
// and the like stayed enabled in the menu, the command bar and the palette and then did nothing.
// These pin the enabling side to the same rule, through the context the UI really builds.

/// The commands that need a target and do nothing on `..`. One from each predicate family that
/// reads `has_target`, so a regression in any of them shows up.
const TARGET_COMMANDS_DEAD_ON_PARENT_DIR: &[(usize, &str)] = &[
    (menu::IDM_EDIT_DELETE, "delete"),
    (menu::IDM_EDIT_RENAME, "rename"),
    (menu::IDM_EDIT_COPY, "copy"),
    (menu::IDM_EDIT_MOVE, "move"),
    (menu::IDM_FILE_COMPRESS, "compress"),
    (menu::IDM_CLIPBOARD_COPY, "clipboard-copy"),
    (menu::IDM_FILE_INFO, "information"),
];

/// Installs `items` in the active pane with the cursor on `focused` and `checked` marked, gives
/// the list the focus, and returns the context the menu, the command bar and the palette read.
fn list_context(
    setup: &mut TestSetup,
    items: Vec<FileItem>,
    focused: i32,
    checked: &[i32],
) -> crate::presentation::command_registry::CommandContext {
    use crate::presentation::windows::window_state::{FocusedPane, StatusUiController};

    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(items)));
    *view.selected_index.lock().unwrap() = Some(focused);
    *view.checked_indices.lock().unwrap() = checked.to_vec();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    StatusUiController::command_context(&setup.state)
}

/// Whether the palette lists the built-in command `id` for an empty query.
fn palette_lists(ctx: &crate::presentation::command_registry::CommandContext, id: usize) -> bool {
    use crate::presentation::command_registry::{PaletteTarget, palette_candidates};
    palette_candidates("", ctx, &[])
        .iter()
        .any(|c| matches!(c.target, PaletteTarget::Builtin(b) if b == id))
}

/// With only `..` under the cursor, the target commands are dimmed and not listed (the core of
/// #3049). Goes red if `has_target` counts the focused row without looking at its kind.
#[test]
fn parent_dir_under_the_cursor_is_not_a_command_target() {
    use crate::presentation::command_registry::enabled;

    let mut setup = TestSetup::new();
    let ctx = list_context(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
        &[],
    );
    assert!(!ctx.has_target, "`..` must not count as a target");
    assert!(ctx.parent_dir_focused);
    for &(id, name) in TARGET_COMMANDS_DEAD_ON_PARENT_DIR {
        assert!(!enabled(id, &ctx), "{name} must be dimmed on `..`");
        assert!(
            !palette_lists(&ctx, id),
            "{name} must not be listed on `..`"
        );
    }
}

/// Execute (`X`) still works on `..` — it moves up — so it stays enabled and listed. Goes red if
/// the fix only flips `has_target` and leaves Execute on `needs_target` (the regression #1274 kept
/// `has_target` true to avoid).
#[test]
fn execute_stays_enabled_on_the_parent_dir() {
    use crate::presentation::command_registry::enabled;

    let mut setup = TestSetup::new();
    let ctx = list_context(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
        &[],
    );
    assert!(enabled(menu::IDM_FILE_EXECUTE, &ctx));
    assert!(palette_lists(&ctx, menu::IDM_FILE_EXECUTE));
}

/// Control: an ordinary file under the cursor (nothing checked) is still the target. Goes red if
/// the exclusion is too broad and also kills the fallback to the focused row.
#[test]
fn focused_file_is_still_a_command_target() {
    use crate::presentation::command_registry::enabled;

    let mut setup = TestSetup::new();
    let ctx = list_context(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        1,
        &[],
    );
    assert!(ctx.has_target);
    assert!(!ctx.parent_dir_focused, "the cursor is not on `..`");
    assert!(
        ctx.target_writable,
        "precondition: the test FS is writable, so delete can be enabled"
    );
    for &(id, name) in TARGET_COMMANDS_DEAD_ON_PARENT_DIR {
        assert!(enabled(id, &ctx), "{name} must be enabled on a file");
    }
}

/// Marks are the target wherever the cursor is: with `a.txt` marked and the cursor back on `..`
/// the commands stay enabled. Goes red if the `..` test ignores the check set.
#[test]
fn marks_count_even_with_the_cursor_on_the_parent_dir() {
    use crate::presentation::command_registry::enabled;

    let mut setup = TestSetup::new();
    let ctx = list_context(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
        &[1],
    );
    assert!(ctx.has_target, "the marked file is the target");
    assert!(
        !ctx.parent_dir_focused,
        "with a mark the cursor row is not what the command receives"
    );
    assert!(enabled(menu::IDM_EDIT_DELETE, &ctx));
}

/// With the tree focused, the list's cursor on `..` says nothing about the target: the target is
/// the tree node, so `parent_dir_focused` stays false. Goes red if the focus test is dropped and
/// the list's `..` leaks into a tree-focused context (Execute would then be enabled from it).
#[test]
fn parent_dir_focus_is_ignored_while_the_tree_has_the_focus() {
    use crate::presentation::windows::window_state::{FocusedPane, StatusUiController};

    let mut setup = TestSetup::new();
    let list = list_context(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
        &[],
    );
    assert!(
        list.parent_dir_focused,
        "precondition: the list cursor is on `..`"
    );

    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    let tree = StatusUiController::command_context(&setup.state);
    assert!(
        !tree.parent_dir_focused,
        "the list's `..` must not count while the tree has the focus"
    );
}

/// If the cursor is merely on `..`, the clipboard and shortcut creation are **silent no-ops**
/// (#1274 review).
///
/// The target becoming empty in the central filter is the **normal state** of the cursor being
/// merely on `..`, so falling straight into the capability check would show a warning with the
/// **wrong reason** ("local only", "copy not supported") in a local folder. The toast itself cannot
/// be observed from the test (`ToastManager` is real Win32 and is `None` in tests), so the test
/// checks via the listing's `set_focus` that the no-op + focus-restore branch was taken rather than
/// the false-warning branch (the warning branch `return`s without restoring the focus).
#[test]
fn clipboard_and_shortcut_are_silent_no_ops_on_the_parent_dir_entry() {
    for id in [
        menu::IDM_CLIPBOARD_COPY,
        menu::IDM_CLIPBOARD_CUT,
        menu::IDM_FILE_CREATE_SHORTCUT,
        menu::IDM_FILE_CREATE_LINK,
    ] {
        let mut setup = TestSetup::new();
        let calls = attach_focused_item(
            &mut setup,
            vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
            0,
        );
        let window = HWND(std::ptr::null_mut());

        FileOpsHandler::handle(window, &mut setup.state, id as u32);

        assert!(
            calls.lock().unwrap().contains(&"set_focus".to_string()),
            "id={id}: on `..` it should return as a no-op + focus restore (fell into a warning with the wrong reason)"
        );
    }
}

/// If the cursor is merely on `..`, the rename dialog is not opened (the 2nd one found in the
/// inventory of #1274).
///
/// Only the inline route of `F2` (`start_inline_rename_at`) was guarded, and the menu "Rename"
/// (`IDM_EDIT_RENAME` → `handle_rename_path`) passed straight through. Letting it through opens a
/// rename dialog that changes the **name of the parent folder**.
#[test]
fn rename_dialog_ignores_the_parent_dir_entry() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        0,
    );

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_EDIT_RENAME as u32)
    });
    assert!(
        dialogs.rename_calls.lock().unwrap().is_empty(),
        "the rename dialog must not be opened for `..`: {:?}",
        dialogs.rename_calls.lock().unwrap()
    );

    // Control: if the cursor is on an ordinary row it opens (the exclusion of `..` has not killed
    // the rename route along with it).
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        1,
    );
    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_EDIT_RENAME as u32)
    });
    assert_eq!(
        dialogs.rename_calls.lock().unwrap().clone(),
        vec!["a.txt".to_string()]
    );
}

// ---- "Go up" while an instant filter is active (#1442) ----
//
// When `[filter] clear_on_go_up` is on, "Go up" while a filter is applied does not navigate but
// only clears the filter. The guard is placed in `NavigationController::navigate_go_up` (the
// convergence point), so here the "routes that take 2 steps" and "routes that do not" are pinned
// down **per entry point**.

/// Places the active pane (index 0) at `C:\test_dir`, installs a listing of `..` + 1 file, and
/// then builds the state with an instant filter applied. It is the same state as right after
/// pressing `/`, typing a matching word, and returning to the list with `Enter` (the Omnibar stays
/// in `Filter` mode and the model is already filtered).
///
/// The return value is the receiver of the submitted enumeration requests.
fn setup_filtered_pane(clear_on_go_up: bool) -> (TestSetup, mpsc::Receiver<VirtualPath>) {
    use crate::domain::config::FilterConfig;
    use crate::presentation::windows::window_state::{NavigationController, OmnibarController};

    let mut setup = TestSetup::with_config(AppConfig {
        filter: Some(FilterConfig {
            clear_on_go_up: Some(clear_on_go_up),
            hide_patterns: None,
            held_scopes_operations: None,
        }),
        ..Default::default()
    });
    NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("the test folder should be openable");
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        1,
    );
    // Connect the receiver of the enumeration jobs after the current path is set (so that the
    // enumerations up to here do not mix into the observation).
    let requested_paths = setup.attach_job_manager();

    OmnibarController::activate(&mut setup.state, HWND(std::ptr::null_mut()));
    pane0_list_view(&setup).set_filter(Some("a"));
    assert!(
        pane0_list_view(&setup).filter_active(),
        "precondition: already filtered"
    );

    (setup, requested_paths)
}

/// The listing view of pane 0. It returns pane 0 whichever pane is active (some tests read it as
/// "the original pane" after moving the active pane to 1).
fn pane0_list_view(setup: &TestSetup) -> &dyn ListViewOperation {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .list_view
        .as_deref()
        .expect("a listing view is installed")
}

/// Whether an enumeration job is attached to the active pane (i.e. whether "Go up" ran as a
/// navigation).
fn listing_in_flight(setup: &TestSetup) -> bool {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .in_flight_listing
        .is_some()
}

/// Sends the listing's `BackSpace` (`ILVN_BACKSPACE`) / row activation (`ILVN_ITEM_ACTIVATED`)
/// through the real `WM_NOTIFY` route. The controller is not called directly, so that the wiring
/// of the entry point (which `navigate_go_up*` it calls) is covered too.
fn send_list_notification(setup: &mut TestSetup, code: u32) {
    use windows::Win32::UI::Controls::NMHDR;

    let nmhdr = NMHDR {
        hwndFrom: HWND(std::ptr::null_mut()),
        idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
        code,
    };
    let lparam = windows::Win32::Foundation::LPARAM(&nmhdr as *const NMHDR as isize);
    unsafe {
        crate::presentation::windows::listview_notify_handler::handle(
            &mut setup.state,
            HWND(std::ptr::null_mut()),
            lparam,
            &nmhdr,
            code,
        );
    }
}

/// #1442: with the setting on, `BackSpace` during a filter only clears the filter the 1st time and
/// moves to the parent folder the 2nd time.
#[test]
fn backspace_clears_the_filter_first_then_goes_up() {
    use crate::presentation::itemviews::item_list_view::ILVN_BACKSPACE;
    use crate::presentation::windows::window_state::OmnibarController;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    let before = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();

    send_list_notification(&mut setup, ILVN_BACKSPACE);

    assert!(
        !pane0_list_view(&setup).filter_active(),
        "the 1st time should clear the filter"
    );
    assert!(
        !OmnibarController::is_active(&setup.state),
        "the filter mode should also be folded back to the path display (if the mode remains, the \
         path-overwrite guard of background updates stays in effect)"
    );
    assert!(
        !listing_in_flight(&setup),
        "the 1st time does not navigate (no enumeration job is submitted)"
    );
    assert_eq!(
        setup.state.ui.pane_manager.panes[0].get_current_path(),
        &before,
        "the current path must not change the 1st time"
    );

    // The 2nd time moves to the parent (it would be pointless if clearing alone made "Go up" stop
    // working).
    send_list_notification(&mut setup, ILVN_BACKSPACE);
    assert!(
        listing_in_flight(&setup),
        "the 2nd time an enumeration job should be attached"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the parent folder should be submitted");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// Control for #1442: with the setting off (the default), a single `BackSpace` moves to the parent
/// even during a filter.
#[test]
fn backspace_goes_up_immediately_when_the_option_is_off() {
    use crate::presentation::itemviews::item_list_view::ILVN_BACKSPACE;

    let (mut setup, requested_paths) = setup_filtered_pane(false);

    send_list_notification(&mut setup, ILVN_BACKSPACE);

    assert!(
        listing_in_flight(&setup),
        "by default it should navigate on the 1st time"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the parent folder should be submitted");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: "Go up" from a command (the command bar "↑", the palette, the menu) also takes 2 steps.
/// If only the keyboard were handled, the same "Go up" would behave differently depending on the
/// entry point.
#[test]
fn the_go_up_command_clears_the_filter_first_too() {
    let (mut setup, _requested_paths) = setup_filtered_pane(true);
    let window = HWND(std::ptr::null_mut());

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);

    assert!(!pane0_list_view(&setup).filter_active());
    assert!(!listing_in_flight(&setup), "the 1st time does not navigate");

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);
    assert!(
        listing_in_flight(&setup),
        "the 2nd time should navigate to the parent"
    );
}

/// #1442: "Go up" run from the command palette (`:`) moves to the parent in one step.
///
/// The palette clears the filter **at the moment it opens** (the cleanup of `activate_command`;
/// the listing returns to all items on the spot), so when the command is chosen there are no
/// hidden rows. Inserting a 1st step here would make the operation a no-op once with nothing
/// changing on screen — the same hole as
/// `go_up_is_not_swallowed_when_the_filter_mode_has_no_query`. If the filter state from before the
/// palette started were carried around and consumed by "Go up", this test would go red.
#[test]
fn the_go_up_command_from_the_palette_moves_in_one_press() {
    use crate::presentation::windows::window_state::OmnibarController;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    let window = HWND(std::ptr::null_mut());

    OmnibarController::activate_command(&mut setup.state, window);
    assert!(
        !pane0_list_view(&setup).filter_active(),
        "precondition: the filter is cleared at the moment the palette opens"
    );

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);

    assert!(
        listing_in_flight(&setup),
        "there are no hidden rows, so \"Go up\" from the palette should navigate in one step"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the parent folder should be submitted");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: with "filter mode but an empty matching word" (just `/` pressed), no 1st step is
/// inserted.
///
/// If the check were made on the Omnibar's mode, **"Go up" would be swallowed once with nothing
/// changing on screen**. There are no hidden rows, so there is nothing to clear.
#[test]
fn go_up_is_not_swallowed_when_the_filter_mode_has_no_query() {
    use crate::presentation::itemviews::item_list_view::ILVN_BACKSPACE;
    use crate::presentation::windows::window_state::OmnibarController;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    // The state after the typed matching word is erased (the mode stays `Filter`).
    pane0_list_view(&setup).set_filter(None);
    assert!(
        OmnibarController::is_active(&setup.state),
        "precondition: the mode stays filter"
    );

    send_list_notification(&mut setup, ILVN_BACKSPACE);

    assert!(
        listing_in_flight(&setup),
        "with no hidden rows it should navigate immediately"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the parent folder should be submitted");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: activating the `..` row (Enter / double-click) navigates as is even during a filter.
///
/// It is an operation that selects a row and opens it, so there is no point in making it 2 steps,
/// and `..` is always visible regardless of the matching word, so this route remains. If this is
/// switched back to `navigate_go_up` (the guarded one), double-clicking `..` during a filter does
/// nothing (as it appears).
#[test]
fn activating_the_parent_dir_row_moves_even_while_filtering() {
    use crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    // Move the cursor to the `..` row.
    pane0_list_view(&setup).set_selected_item(0);

    send_list_notification(&mut setup, ILVN_ITEM_ACTIVATED);

    assert!(
        pane0_list_view(&setup).filter_active(),
        "activating `..` does not clear the filter"
    );
    assert!(
        listing_in_flight(&setup),
        "it should navigate to the parent as is"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the parent folder should be submitted");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #2879: a symbolic link row on an FS without shell capability (SFTP equivalent) submits a check
/// of its target to a background job before opening it as a file, **whichever entry point it is
/// opened from**. If any of activation (Enter / double-click), `X` (`IDM_FILE_EXECUTE`) or "Open"
/// (`IDM_FILE_OPEN`) is switched back to calling `open_file_item` directly, only that entry point
/// shows a "cannot open" notification for a link to a folder.
#[test]
fn every_entry_defers_a_remote_symlink_row_to_resolution() {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED;

    type Entry = fn(&mut TestSetup);
    let entries: [(&str, Entry); 3] = [
        ("activation", |setup| {
            send_list_notification(setup, ILVN_ITEM_ACTIVATED)
        }),
        ("X", |setup| {
            let window = HWND(std::ptr::null_mut());
            FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXECUTE as u32);
        }),
        ("open", |setup| {
            let window = HWND(std::ptr::null_mut());
            NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_OPEN as u32);
        }),
    ];
    for (name, entry) in entries {
        let mut setup = TestSetup::new();
        let _requested_paths = setup.attach_job_manager();
        let link = FileItem::new(
            "link".to_string(),
            std::path::PathBuf::from("C:\\test_dir\\link"),
            FileType::Symlink,
            8,
            None,
            0,
        );
        let view = crate::tests::mocks::MockListView::new();
        view.set_model(Box::new(FileItemModel::new(vec![link])));
        setup.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .list_view = Some(Box::new(view));
        pane0_list_view(&setup).set_selected_item(0);

        entry(&mut setup);

        assert!(
            setup.state.ui.in_flight_shortcut.is_some(),
            "{name}: a symbolic link row should wait for the check of its target"
        );
        assert!(
            !setup
                .fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_) | CallLog::BrowserUrl(_))),
            "{name}: it should not be opened as a file before the check: {:?}",
            setup.fs.get_calls()
        );
    }
}

// ===== Open in new tab (#1418) =====

/// Builds a state with `list_dir` focused in the listing and `C:\tree_dir` selected in the tree.
/// So that one run can tell which of the two the target of `open-in-new-tab` is taken from,
/// **different folders are placed in the two**.
fn setup_for_open_in_new_tab() -> TestSetup {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::tests::mocks::{MockListView, MockTreeView};
    use std::path::PathBuf;

    let mut setup = TestSetup::new();

    let list_item = FileItem::new(
        "list_dir".to_string(),
        PathBuf::from(r"C:\list_dir"),
        FileType::Directory,
        0,
        None,
        0,
    );
    let mock = MockListView::new();
    *mock.item_count.lock().unwrap() = 1;
    *mock.model_items.lock().unwrap() = vec![list_item];
    *mock.selected_index.lock().unwrap() = Some(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(mock));

    let tree_node = FileItem::new(
        "tree_dir".to_string(),
        PathBuf::from(r"C:\tree_dir"),
        FileType::Directory,
        0,
        None,
        0,
    );
    let tv = MockTreeView::new(vec![tree_node]);
    TreeViewOperation::select_node(&tv, 0);
    setup.state.ui.tree_view_state.view = Some(Box::new(tv));
    setup
        .state
        .ui
        .tree_view_state
        .item_map
        .insert(0, VirtualPath::Physical(PathBuf::from(r"C:\tree_dir")));

    setup
}

fn opened_tab_path(setup: &TestSetup) -> VirtualPath {
    let tabs = &setup.state.ui.pane_manager.panes[0].tabs;
    assert_eq!(tabs.len(), 2, "one background tab should be added");
    tabs[1].navigator.get_current_path().clone()
}

/// The target of `open-in-new-tab` (#1418) is decided by **the side focused last**. The listing
/// side.
#[test]
fn open_in_new_tab_targets_the_focused_list_row() {
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = setup_for_open_in_new_tab();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

    let res = NavigationHandler::handle(
        HWND(std::ptr::null_mut()),
        &mut setup.state,
        menu::IDM_TAB_OPEN_IN_NEW_TAB as u32,
    );

    assert!(res.is_some(), "it should be wired to the handler");
    assert_eq!(
        opened_tab_path(&setup),
        VirtualPath::Physical(std::path::PathBuf::from(r"C:\list_dir"))
    );
    assert_eq!(
        setup.state.ui.pane_manager.panes[0].active_tab_index(),
        0,
        "it opens in the background (the displayed tab does not switch)"
    );
}

/// When the tree has the focus, the selected node is the target. If this were fixed to the
/// listing, running it from the tree's right-click menu would open the listing's cursor row (a
/// place different from the row being looked at).
#[test]
fn open_in_new_tab_targets_the_selected_tree_node_when_the_tree_has_focus() {
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = setup_for_open_in_new_tab();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

    NavigationHandler::handle(
        HWND(std::ptr::null_mut()),
        &mut setup.state,
        menu::IDM_TAB_OPEN_IN_NEW_TAB as u32,
    );

    assert_eq!(
        opened_tab_path(&setup),
        VirtualPath::Physical(std::path::PathBuf::from(r"C:\tree_dir"))
    );
}

/// From the tree's right-click menu the item acts on the place the menu carried, not on what the
/// tree resolves at run time (#3044, PR #3158 review). The menu's modal loop can rebuild the tree
/// (a settings change, a watch refresh) — then the node is gone or the selection is back on the
/// current location — and re-resolving would open that instead of the right-clicked folder. The
/// carried place is consumed, so a later command from elsewhere resolves normally.
#[test]
fn open_in_new_tab_uses_the_place_the_tree_menu_carried() {
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = setup_for_open_in_new_tab();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    setup.state.ui.tree_view_state.menu_target = Some(VirtualPath::Physical(
        std::path::PathBuf::from(r"C:\right_clicked"),
    ));

    NavigationHandler::handle(
        HWND(std::ptr::null_mut()),
        &mut setup.state,
        menu::IDM_TAB_OPEN_IN_NEW_TAB as u32,
    );

    assert_eq!(
        opened_tab_path(&setup),
        VirtualPath::Physical(std::path::PathBuf::from(r"C:\right_clicked")),
        "the item re-resolved the tree instead of using the carried place"
    );
    assert!(
        setup.state.ui.tree_view_state.menu_target.is_none(),
        "the carried place was not consumed"
    );
}

/// If the focus row is not a folder, nothing happens (the command is always enabled, so it is the
/// run that ends up as a no-op that absorbs this).
#[test]
fn open_in_new_tab_does_nothing_on_a_file_row() {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::FocusedPane;
    use crate::tests::mocks::MockListView;

    let mut setup = TestSetup::new();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    let mock = MockListView::new();
    *mock.item_count.lock().unwrap() = 1;
    *mock.model_items.lock().unwrap() = vec![FileItem::new(
        "a.txt".to_string(),
        std::path::PathBuf::from(r"C:\a.txt"),
        FileType::File,
        0,
        None,
        0,
    )];
    *mock.selected_index.lock().unwrap() = Some(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(mock));

    NavigationHandler::handle(
        HWND(std::ptr::null_mut()),
        &mut setup.state,
        menu::IDM_TAB_OPEN_IN_NEW_TAB as u32,
    );

    assert_eq!(
        setup.state.ui.pane_manager.panes[0].tabs.len(),
        1,
        "a file row does not add a tab"
    );
}

// ===== Cursor jump to the start/end (#1390) =====

/// Checks that the command is dispatched to the list or the tree depending on the focus. If
/// `last_focused_pane` is the listing, only the list's `navigate_to_edge` is called and nothing is
/// queued to the tree. Conversely, after switching to the tree, calls are queued to the tree side
/// only.
#[test]
fn edge_jump_commands_route_to_focused_view() {
    use crate::presentation::windows::window_state::FocusedPane;
    use crate::tests::mocks::{MockListView, MockTreeView};

    let mut setup = TestSetup::new();

    let list_mock = MockListView::new();
    let list_calls = list_mock.calls.clone();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(list_mock));

    let tree_mock = MockTreeView::new(vec![]);
    let tree_calls = tree_mock.calls.clone();
    setup.state.ui.tree_view_state.view = Some(Box::new(tree_mock));

    let ids = [
        menu::IDM_CURSOR_FIRST,
        menu::IDM_CURSOR_LAST,
        menu::IDM_EXTEND_TO_FIRST,
        menu::IDM_EXTEND_TO_LAST,
    ];

    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    for id in ids {
        NavigationHandler::handle(HWND(std::ptr::null_mut()), &mut setup.state, id as u32);
    }
    assert_eq!(
        *list_calls.lock().unwrap(),
        vec![
            "navigate_to_edge(false,false)",
            "navigate_to_edge(true,false)",
            "navigate_to_edge(false,true)",
            "navigate_to_edge(true,true)",
        ]
    );
    assert!(
        tree_calls.lock().unwrap().is_empty(),
        "nothing is queued to the tree while the listing has the focus"
    );

    list_calls.lock().unwrap().clear();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    for id in ids {
        NavigationHandler::handle(HWND(std::ptr::null_mut()), &mut setup.state, id as u32);
    }
    assert_eq!(
        *tree_calls.lock().unwrap(),
        vec![
            "navigate_to_edge(false,false)",
            "navigate_to_edge(true,false)",
            "navigate_to_edge(false,true)",
            "navigate_to_edge(true,true)",
        ]
    );
    assert!(
        list_calls.lock().unwrap().is_empty(),
        "nothing is queued to the listing while the tree has the focus"
    );
}

/// `IDM_FILE_OPEN` (right-click "Open" / command palette) also **opens the real entity of the row
/// in cloud-based search results** (#1715).
///
/// The derivation of the destination is concentrated in the single place
/// `VirtualPath::child_for_listing_item`, the same as for listing activation and middle-click. If
/// it goes back to `current.join(&item.name)`, then in a search from the base `/Work` that found
/// `/Work/Sub/Hit` it would open `/Work/Hit` (on Google Drive / Box that becomes an invalid path
/// built from the display name as a file_id).
#[test]
fn opening_a_cloud_search_hit_navigates_to_the_row_location() {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::domain::virtual_path::SearchQuery;
    use crate::tests::mocks::{MockFileSystem, MockListView};

    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    // Equivalent to signed in (without a resolution target for `dropbox://`, FS resolution fails
    // and the request is not sent).
    setup
        .state
        .services
        .cloud_fs
        .set_dropbox(Some(Arc::new(MockFileSystem::new(vec![]))));

    let base = VirtualPath::from_string("https://www.dropbox.com/home/Work");
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("Hit")),
        });
    let mock = MockListView::new();
    *mock.item_count.lock().unwrap() = 1;
    *mock.model_items.lock().unwrap() = vec![FileItem::new(
        "Hit".to_string(),
        std::path::PathBuf::from("https://www.dropbox.com/home/Work/Sub/Hit"),
        FileType::Directory,
        0,
        None,
        0,
    )];
    *mock.selected_index.lock().unwrap() = Some(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(mock));

    let res = NavigationHandler::handle(
        HWND(std::ptr::null_mut()),
        &mut setup.state,
        menu::IDM_FILE_OPEN as u32,
    );
    assert!(res.is_some(), "it should be wired to the handler");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("an enumeration request for the focus row should be submitted");
    assert_eq!(
        requested,
        VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
        "it should open the real entity the search result row points to (under a subfolder)"
    );
    assert_ne!(
        requested,
        base.join("Hit").expect("a location that has children"),
        "it fell back to joining onto the base (`Search::join`)"
    );
}

// ─── "Open" in a synthetic listing of a pseudo root (#1718) ───────────────────────────

/// The setup for one kind of synthetic listing of a pseudo root.
///
/// The row's `path` is not "a child of the current location" but the real entity of each service
/// (the real URL), or a pseudo root further below. Joining it with the current location yields a
/// garbage path that begins with a pseudo scheme.
struct SyntheticListingCase {
    /// The current location. A pseudo root is represented by a `VirtualPath::Physical` path string.
    current: &'static str,
    row_name: &'static str,
    row_path: &'static str,
}

/// The same 4 kinds as activation (5 examples counting `pinned://`). `drives://` rows are absolute
/// paths, so they pass through the ordinary derivation and are not needed here.
const SYNTHETIC_LISTINGS: &[SyntheticListingCase] = &[
    SyntheticListingCase {
        current: "onedrive-root://",
        row_name: "OneDrive Business",
        row_path: "https://contoso-my.sharepoint.com/personal/user/Documents",
    },
    SyntheticListingCase {
        current: "sharepoint-root://",
        row_name: "Team",
        row_path: "sharepoint-site://https://contoso.sharepoint.com/sites/Team",
    },
    SyntheticListingCase {
        current: "sharepoint-site://https://contoso.sharepoint.com/sites/Team",
        row_name: "ドキュメント",
        row_path: "https://contoso.sharepoint.com/sites/Team/Documents",
    },
    SyntheticListingCase {
        current: "cloud://",
        row_name: "OneDrive",
        row_path: "onedrive-root://",
    },
    // A pinned section root. If a local absolute path were plugged in, then even with the branch
    // dropped it would pass through the "absolute paths as is" of `child_for_listing_item`, and
    // the omission would go unnoticed.
    SyntheticListingCase {
        current: "pinned://",
        row_name: "OneDrive",
        row_path: "onedrive-root://",
    },
];

/// The entry points of "Open". Whichever is fired on the same row, there must be exactly one
/// destination.
#[derive(Clone, Copy, Debug)]
enum OpenEntry {
    /// Listing activation (double-click / Enter).
    Activated,
    /// Right-click "Open" / command palette Open.
    FileOpen,
    /// `X` (execute).
    Execute,
}

/// Opens the row of `case` via `entry` and returns the path of the submitted enumeration request.
///
/// Placeholder rows for not-signed-in services (`onedrive-personal://` and the like) are not used —
/// the sign-in confirmation `MessageBox` would open and the test would never return.
fn open_synthetic_row(case: &SyntheticListingCase, entry: OpenEntry) -> VirtualPath {
    use crate::tests::mocks::MockListView;

    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    // Equivalent to signed in (when the row's real entity is a cloud URL, the request is not sent
    // without a resolution target).
    let cloud: Arc<MockFileSystem> = Arc::new(MockFileSystem::new(vec![]));
    setup
        .state
        .services
        .cloud_fs
        .set_onedrive_business(Some(cloud.clone()));
    setup.state.services.cloud_fs.set_sharepoint(Some(cloud));

    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::Physical(std::path::PathBuf::from(
            case.current,
        )));
    let mock = MockListView::new();
    *mock.item_count.lock().unwrap() = 1;
    *mock.model_items.lock().unwrap() = vec![FileItem::new(
        case.row_name.to_string(),
        std::path::PathBuf::from(case.row_path),
        FileType::Directory,
        0,
        None,
        0,
    )];
    *mock.selected_index.lock().unwrap() = Some(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(mock));

    let window = HWND(std::ptr::null_mut());
    match entry {
        OpenEntry::Activated => {
            // Send it through the real `WM_NOTIFY` route (to cover the entry point's wiring too).
            let nmhdr = windows::Win32::UI::Controls::NMHDR {
                hwndFrom: window,
                idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
                code: crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED,
            };
            let lparam = windows::Win32::Foundation::LPARAM(
                &nmhdr as *const windows::Win32::UI::Controls::NMHDR as isize,
            );
            unsafe {
                crate::presentation::windows::listview_notify_handler::handle(
                    &mut setup.state,
                    window,
                    lparam,
                    &nmhdr,
                    crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED,
                );
            }
        }
        OpenEntry::FileOpen => {
            let res =
                NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_OPEN as u32);
            assert!(
                res.is_some(),
                "`IDM_FILE_OPEN` should be wired to the handler"
            );
        }
        OpenEntry::Execute => {
            let res =
                FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXECUTE as u32);
            assert!(
                res.is_some(),
                "`IDM_FILE_EXECUTE` should be wired to the handler"
            );
        }
    }

    requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .unwrap_or_else(|_| {
            panic!(
                "{:?}: an enumeration request should be submitted for the {} row `{}` (joining with \
                 the current location is accepted by no FS and stops at the `UnsupportedScheme` \
                 modal)",
                entry, case.current, case.row_path
            )
        })
}

/// **In a synthetic listing of a pseudo root, opening from any entry point goes to the row's real
/// entity** (#1718).
///
/// The row's `path` is the service's real entity itself, and joining it with the current location
/// (`current.join(display name)`) yields a path that points nowhere, such as
/// `onedrive-root://\OneDrive Business`. Previously only activation branched on the 4 kinds, so on
/// the same row Enter could open it while "Open" ended in a modal saying
/// "This scheme is not supported: onedrive-root://".
#[test]
fn every_entry_opens_the_row_location_in_a_synthetic_listing() {
    for case in SYNTHETIC_LISTINGS {
        let expected = VirtualPath::from_string(case.row_path);
        let joined = VirtualPath::Physical(std::path::PathBuf::from(case.current))
            .join(case.row_name)
            .expect("a location that has children");

        let mut opened = Vec::new();
        for entry in [
            OpenEntry::Activated,
            OpenEntry::FileOpen,
            OpenEntry::Execute,
        ] {
            let requested = open_synthetic_row(case, entry);
            assert_eq!(
                requested, expected,
                "{:?}: the {} row should open the real entity `{}`",
                entry, case.current, case.row_path
            );
            assert_ne!(
                requested, joined,
                "{:?}: it fell back to joining with the current location ({})",
                entry, case.current
            );
            opened.push((entry, requested));
        }

        // If a branch is written per entry point, this splits (the form #1718 stepped on).
        assert!(
            opened.windows(2).all(|w| w[0].1 == w[1].1),
            "the same row has different destinations depending on the entry point: {opened:?}"
        );
    }
}

// ---- Handling of items that cannot be sent to the Recycle Bin (#1706) ----
//
// For a user who answered "Move to the Recycle Bin?", an irreversible delete must not be done as
// collateral damage. Items that cannot be sent are **excluded from the Recycle Bin send** while the
// rest is deleted, and the excluded ones are announced with a toast. The rule that decides "can it
// be sent" from the shape of the name is held by the real-FS-side check
// (`local_filesystem::abnormal_name_tests::can_move_to_trash_reports_the_abnormal_ones`); here the
// mock is only made to declare the facts, and the UI's sorting is checked.

/// Builds the delete targets (a list of `(path, display name)`).
fn delete_targets(names: &[&str]) -> Vec<(std::path::PathBuf, String)> {
    names
        .iter()
        .map(|n| {
            (
                std::path::PathBuf::from(format!(r"C:\test_dir\{n}")),
                (*n).to_string(),
            )
        })
        .collect()
}

/// Even if items that cannot be sent are mixed in, **the rest is sent to the Recycle Bin**. Only
/// the rest appears in the confirmation dialog.
#[test]
fn trashing_skips_the_untrashable_and_keeps_deleting_the_rest() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);

    let fs = setup.fs.clone();
    fs.set_untrashable(std::path::PathBuf::from(r"C:\test_dir\dot."));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            delete_targets(&["a.txt", "dot."]),
            fs.clone(),
            w,
            false,
        )
    });
    notifier.wait_for_completion(crate::application::job_manager::file_op::DELETE_ITEMS);

    assert_eq!(
        *dialogs.delete_confirm_names.lock().unwrap(),
        vec!["a.txt".to_string()],
        "only what will actually be deleted appears in the confirmation dialog"
    );
    assert_eq!(
        *dialogs.delete_confirm_permanent.lock().unwrap(),
        Some(false),
        "the whole selection must not be switched to permanent deletion"
    );
    assert!(
        fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(paths) if paths == &vec![std::path::PathBuf::from(r"C:\test_dir\a.txt")]
        )),
        "only what can be sent should be deleted: {:?}",
        fs.get_calls()
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "it must not turn into a permanent deletion: {:?}",
        fs.get_calls()
    );
}

/// If there are only items that cannot be sent, it does not get as far as the confirmation dialog
/// (there is not a single item to delete).
#[test]
fn trashing_only_untrashable_items_never_reaches_the_confirm_dialog() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);

    let fs = setup.fs.clone();
    fs.set_untrashable(std::path::PathBuf::from(r"C:\test_dir\dot."));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            delete_targets(&["dot."]),
            fs.clone(),
            w,
            false,
        )
    });

    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "no confirmation if there is nothing to delete"
    );
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_)
        )),
        "nothing is deleted: {:?}",
        fs.get_calls()
    );
}

/// A local file whose path reaches `MAX_PATH` is kept out of a send to the Recycle Bin before the
/// confirmation (#3048), through the real `LocalFileSystem`.
///
/// The shell deletes such a file **permanently and silently** when asked to recycle it, so if the
/// decision ever stops covering it, the confirmation would say "delete" and the file would be gone
/// for good. The real file system is used because the decision lives in its
/// `can_move_to_trash` — the mock's `set_untrashable` would pass whatever the rule says.
#[test]
fn trashing_a_local_path_at_max_path_never_reaches_the_confirm_dialog() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);

    use std::os::windows::ffi::OsStrExt;
    // `recycle_bin::temp_dir` reaps orphans through the shell on first use.
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let utf16_len = |p: &std::path::Path| p.as_os_str().encode_wide().count();
    let tmp = crate::tests::recycle_bin::temp_dir();
    let name = "long.txt";
    let base = utf16_len(tmp.path()) + 2 + name.len();
    let dir = tmp.path().join("d".repeat(260 - base));
    std::fs::create_dir(&dir).expect("create dir");
    let file = dir.join(name);
    std::fs::write(&file, b"x").expect("create file");
    assert_eq!(
        utf16_len(&file),
        260,
        "premise: exactly MAX_PATH in UTF-16 code units"
    );

    let fs: std::sync::Arc<dyn crate::domain::FileSystem> =
        std::sync::Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            vec![(file.clone(), name.to_string())],
            fs.clone(),
            w,
            false,
        )
    });

    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "no confirmation: the only item cannot go to the Recycle Bin"
    );
    assert!(file.exists(), "the file must not be deleted");
}

/// For permanent deletion (`Shift+Delete`), items that cannot be sent are **not excluded**.
///
/// The reason for excluding is that they do not go into the Recycle Bin, so on a route that does
/// not use the Recycle Bin in the first place they remain targets.
#[test]
fn permanent_delete_keeps_the_untrashable_items() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);

    let fs = setup.fs.clone();
    fs.set_untrashable(std::path::PathBuf::from(r"C:\test_dir\dot."));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            delete_targets(&["a.txt", "dot."]),
            fs.clone(),
            w,
            true,
        )
    });
    notifier.wait_for_completion(crate::application::job_manager::file_op::DELETE_ITEMS);

    assert_eq!(
        *dialogs.delete_confirm_names.lock().unwrap(),
        vec!["a.txt".to_string(), "dot.".to_string()],
        "both are targets in permanent deletion"
    );
    assert!(
        fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(paths) if paths.len() == 2
        )),
        "both should be permanently deleted: {:?}",
        fs.get_calls()
    );
}

// ─── Operation confirmation policy (#1484) ──────────────────────────────────────────────

/// Writes `[confirmations]` **to the real file**.
///
/// The `AppConfig` passed to `WindowState::new` is used only for the restore at startup; what
/// `WindowState::confirmation_policy` reads is the `ConfigRepository` (i.e. the file). If these
/// are mixed up, the test goes green although the setting never arrived.
fn write_confirmations(setup: &TestSetup, body: &str) {
    std::fs::write(
        setup._config_file.path(),
        format!("[confirmations]\n{body}"),
    )
    .expect("the config file should be writable");
}

/// Turning off the delete confirmation deletes **without showing the confirmation dialog**
/// (#1484).
///
/// The check is made not by "the dialog returned `false`" but by **there being no record of it
/// being called**. The mock's default return value is `false`, so the result alone cannot be told
/// apart from "it was shown and declined".
#[test]
fn turning_off_the_delete_confirmation_deletes_without_asking() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    write_confirmations(&setup, "before_delete = false\n");
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let fs = setup.fs.clone();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            delete_targets(&["a.txt"]),
            fs.clone(),
            w,
            false,
        )
    });
    notifier.wait_for_completion(crate::application::job_manager::file_op::DELETE_ITEMS);

    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "the dialog was shown although the confirmation was turned off"
    );
    assert!(
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "with the confirmation turned off it should proceed to the delete: {:?}",
        fs.get_calls()
    );
}

/// The confirmations for normal deletion and permanent deletion are **separate toggles** (#1484).
///
/// The combination corresponding to Files' "confirm permanent deletion only" (normal off /
/// permanent on) must hold. If both read a single field, permanent deletion would also go
/// unconfirmed here.
#[test]
fn the_permanent_delete_confirmation_has_its_own_toggle() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    write_confirmations(
        &setup,
        "before_delete = false\nbefore_permanent_delete = true\n",
    );
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs
        .delete_confirm_results
        .lock()
        .unwrap()
        .push_back(true);
    let fs = setup.fs.clone();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(
            s,
            delete_targets(&["a.txt"]),
            fs.clone(),
            w,
            true,
        )
    });
    notifier.wait_for_completion(crate::application::job_manager::file_op::DELETE_ITEMS);

    assert_eq!(
        *dialogs.delete_confirm_names.lock().unwrap(),
        vec!["a.txt".to_string()],
        "even the permanent deletion confirmation has disappeared"
    );
    assert_eq!(
        *dialogs.delete_confirm_permanent.lock().unwrap(),
        Some(true)
    );
}

/// Installs 2 panes, listings and a job manager for the transfer tests.
///
/// The active pane (0) has 1 item `a.txt` in `C:\test_dir`, and the cursor is on that row. The
/// opposite pane (1) is `C:\other_dir`, i.e. the destination of the transfer.
fn setup_for_transfer(setup: &mut TestSetup) -> Arc<MockDialogService> {
    setup_for_transfer_capturing(setup).0
}

/// In addition to [`setup_for_transfer`], also returns where completion notifications are
/// recorded. It is needed to wait with `wait_for_completion` until the job has reached the FS (the
/// destination of `CallLog::CopyItems`) before looking at it.
fn setup_for_transfer_capturing(
    setup: &mut TestSetup,
) -> (
    Arc<MockDialogService>,
    Arc<crate::tests::mocks::CapturingFileOperationNotifier>,
) {
    use crate::presentation::windows::window_state::FocusedPane;

    setup.make_dual_panes("C:\\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(
        vec![FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("C:\\test_dir\\a.txt"),
            FileType::File,
            0,
            None,
            0,
        )],
        vec![],
    );
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    (dialogs, notifier)
}

/// By default there is no confirmation before a copy, i.e. the **current behavior** (#1484).
#[test]
fn a_copy_does_not_ask_by_default() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "the confirmation dialog was shown by default"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "by default the transfer should be submitted as is"
    );
}

/// With the copy confirmation enabled it appears, and **if declined, no job is submitted**
/// (#1484).
///
/// The body contains the count and the destination — with only "Copy?" the user would press Yes
/// without knowing where it is going to be carried.
#[test]
fn turning_on_the_copy_confirmation_asks_and_a_refusal_submits_nothing() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations(&setup, "before_copy = true\n");
    // No return value is queued, i.e. the mock's default `false` (decline).

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.confirm_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the confirmation dialog did not appear");
    // The expected values are also built with `fl!` (#1663). If the key were written directly, it
    // would fail only when a test that calls `i18n::init` in the same binary ran first, i.e. it
    // would depend on test order. This settles that the wording for a copy of 1 item was chosen;
    // whether that text contains the item name and the destination is checked by
    // `the_transfer_confirmation_names_the_items_and_the_destination`, which reads the catalog
    // directly.
    assert_eq!(
        calls[0].0,
        crate::fl!("confirm-transfer-copy-title"),
        "it is not the heading of the copy confirmation"
    );
    assert_eq!(
        calls[0].1,
        crate::fl!(
            "confirm-transfer-copy-one",
            name = "a.txt",
            dest = "C:\\other_dir"
        ),
        "it is not the wording for a copy of 1 item"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "the transfer was submitted although it was declined"
    );
    // **Take the label down too.** The only thing that consumes `current_op_label` is the `take()`
    // in `with_job_manager_history`, so if it exits on decline the label remains, and the progress
    // of the next submitted job that has no label (New Folder, New File) would call itself "Copy".
    assert_eq!(
        setup.state.ui.current_op_label, None,
        "the operation label remains although it was declined"
    );
}

/// The transfer confirmation **names the items and the destination** (#1484).
///
/// With only "Copy?" the user would press Yes without knowing where it is going to be carried. The
/// catalog is read directly without initializing i18n (#1384 / #1663), so **both** ja and en are
/// measured — if only one of them drops an argument, the destination disappears in that language
/// only.
#[test]
fn the_transfer_confirmation_names_the_items_and_the_destination() {
    let catalogs = [
        ("ja", include_str!("../../../assets/i18n/ja/nextfiler.ftl")),
        ("en", include_str!("../../../assets/i18n/en/nextfiler.ftl")),
    ];
    // (key, the variables that must appear in the body)
    let expected: [(&str, &[&str]); 6] = [
        ("confirm-transfer-copy-title", &[]),
        ("confirm-transfer-move-title", &[]),
        ("confirm-transfer-copy-one", &["$name", "$dest"]),
        ("confirm-transfer-move-one", &["$name", "$dest"]),
        ("confirm-transfer-copy", &["$count", "$dest"]),
        ("confirm-transfer-move", &["$count", "$dest"]),
    ];

    for (lang, src) in catalogs {
        for (key, vars) in expected {
            let line = src
                .lines()
                .find(|l| l.strip_prefix(key).is_some_and(|r| r.starts_with(" = ")))
                .unwrap_or_else(|| panic!("{lang} has no {key}"));
            for var in vars {
                assert!(line.contains(var), "{key} in {lang} lacks {var}: {line}");
            }
        }
    }
}

/// Even with the copy confirmation enabled, **the move toggle is separate** (#1484).
///
/// If both read a single field, a "confirm copies only" setting would stop moves too.
#[test]
fn the_copy_toggle_does_not_gate_a_move() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations(&setup, "before_copy = true\nbefore_move = false\n");

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, true, TransferPlacement::Flat)
    });

    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "a move was stopped by the copy toggle"
    );
    assert!(setup.state.ui.processing_tasks_count > 0);
}

// ─── Mask-based transfer with a held filter (#2229) ──────────────────────────────

/// A mask-based transfer with a held filter always asks for confirmation even if the confirmation
/// setting (`before_copy`) is not enabled, and adds a note about the mask to the body. If accepted,
/// it is submitted (the same convention as the lift in #1439).
///
/// Fails when: even with a mask it skips the confirmation at the default, or the body has no note
/// about the mask.
#[test]
fn masked_transfer_always_confirms_and_names_the_mask() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    // `config_repository` is a store separate from the `AppConfig` passed to
    // `TestSetup::with_config` (it reads a real file in the temp directory), so to affect the
    // reading side, write to the file just as `write_confirmations` does (as the note of #1420
    // says).
    std::fs::write(
        setup._config_file.path(),
        "[filter]\nheld_scopes_operations = true\n",
    )
    .expect("the config file should be writable");
    setup.make_dual_panes("C:\\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .held_filter = Some("*.txt".to_string());
    dialogs.push_confirm_result(true);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.confirm_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "even with the confirmation setting off by default, a mask-based transfer should ask: {calls:?}"
    );
    let mask_note = crate::fl!("confirm-transfer-mask-note", mask = "*.txt");
    assert!(
        calls[0].1.contains(&mask_note),
        "the body has no note about the mask: {}",
        calls[0].1
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted although it was accepted"
    );
}

/// When a mask-based transfer is headed into a folder under itself, it is refused before reaching
/// the confirmation and nothing is submitted (#2229). Without a mask, the shell/FS side rejects
/// "the destination is a subfolder of the source", but a mask-based transfer breaks the folders
/// down into files and carries them without creating folders, so that protection does not work
/// and it would silently create a nesting such as `sub\sub\…`.
///
/// Fails when: it proceeds to the confirmation, or it submits.
#[test]
fn masked_transfer_into_its_own_subfolder_is_refused() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    std::fs::write(
        setup._config_file.path(),
        "[filter]\nheld_scopes_operations = true\n",
    )
    .expect("the config file should be writable");
    // Move the opposite pane under the folder (`sub`) that is itself chosen with the mask.
    setup
        .fs
        .set_directory_listing(std::path::PathBuf::from(r"C:\test_dir\sub\deeper"), vec![]);
    setup.make_dual_panes(r"C:\test_dir\sub\deeper");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .held_filter = Some("*.txt".to_string());

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "a transfer into itself should not proceed to the confirmation"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "a transfer into itself should not be submitted"
    );
}

/// For a conditional copy (#1451), if not one of the directly selected files matches the
/// condition, it neither proceeds to the confirmation nor submits (the selection is not empty, so
/// it does not return silently but tells the reason).
///
/// Fails when: a selection that falls outside the condition proceeds to the confirmation, or is
/// submitted.
#[test]
fn filtered_transfer_with_no_matching_item_queues_nothing() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_file("a.txt", 10)], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_filtered(s, w, false, "*.jpg")
    });

    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "a non-matching selection should not proceed to the confirmation"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it should not be submitted"
    );
}

/// A conditional copy (#1451) refuses an entry in which no filtering condition remains (only
/// `content:`, etc.) — carrying on as is would "carry everything while thinking it was filtered".
///
/// Fails when: it proceeds to the confirmation with no condition, or is submitted.
#[test]
fn filtered_transfer_without_a_usable_condition_is_refused() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    for query in [
        "",
        "content:foo",
        "*.log content:ERROR",
        "*.log after:tomorrow",
        "*.log empty:bogus",
        "m/^img",
    ] {
        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_transfer_filtered(s, w, false, query)
        });
        assert!(
            dialogs.confirm_calls.lock().unwrap().is_empty(),
            "{query:?} should not proceed to the confirmation"
        );
        assert_eq!(
            setup.state.ui.processing_tasks_count, 0,
            "{query:?} should not be submitted"
        );
    }
}

/// When a folder is selected in a conditional copy (#1451), it is treated like the held filter as a
/// mask-based transfer: it always asks for confirmation and shows the condition in the body. If
/// accepted, it is submitted.
///
/// Fails when: it skips the confirmation, the body has no condition, or it does not submit even
/// when accepted.
#[test]
fn filtered_transfer_of_a_folder_confirms_with_the_condition() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    dialogs.push_confirm_result(true);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_filtered(s, w, false, "*.jpg")
    });

    let calls = dialogs.confirm_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "a mask-based transfer should ask: {calls:?}"
    );
    let mask_note = crate::fl!("confirm-transfer-mask-note", mask = "*.jpg");
    assert!(
        calls[0].1.contains(&mask_note),
        "the body has no note about the condition: {}",
        calls[0].1
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted although it was accepted"
    );
}

// ---- Conditional delete (#2240) ----

/// A conditional delete refuses an entry in which no filtering condition remains and does not
/// submit a scan job (a rule shared with `handle_transfer_filtered`, #1451).
///
/// Fails when: a scan job is submitted, or it lands in `pending_filtered_delete`.
#[test]
fn filtered_delete_refuses_unusable_conditions() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    for query in [
        "",
        "content:foo",
        "*.log content:ERROR",
        "*.log empty:bogus",
        "m/^img",
    ] {
        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_delete_filtered(s, w, query, "cond")
        });
        assert!(
            dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "{query:?} should not proceed to the confirmation"
        );
        assert_eq!(
            setup.state.ui.processing_tasks_count, 0,
            "{query:?} should not submit a scan"
        );
        assert!(
            setup.state.ui.pending_filtered_delete.is_empty(),
            "{query:?} should not register a scan wait"
        );
    }
}

/// If the selection is empty, it returns silently (the same rule as `handle_transfer_filtered`).
#[test]
fn filtered_delete_on_empty_selection_is_silent() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "cond")
    });

    assert!(dialogs.error_calls.lock().unwrap().is_empty());
    assert!(setup.state.ui.pending_filtered_delete.is_empty());
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// If a root (a drive, etc.) is selected, it refuses without even submitting a scan (the same
/// gatekeeper as delete).
#[test]
fn filtered_delete_refuses_root() {
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};
    use crate::tests::mocks::MockTreeView;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();

    let root_node = verify_dir("C:\\");
    let tv = MockTreeView::new(vec![root_node]);
    TreeViewOperation::select_node(&tv, 0);
    setup.state.ui.tree_view_state.view = Some(Box::new(tv));
    setup
        .state
        .ui
        .tree_view_state
        .item_map
        .insert(0, VirtualPath::Physical(std::path::PathBuf::from(r"C:\")));
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "cond")
    });

    assert!(
        dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, msg)| msg == &crate::fl!("error-root-not-deletable")),
        "it should tell that a root cannot be deleted: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    assert!(setup.state.ui.pending_filtered_delete.is_empty());
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// A selection in the Recycle Bin listing is not a target of conditional delete (it does not fall
/// back to a normal delete, and tells that it cannot be used).
#[test]
fn filtered_delete_refuses_recycle_bin_listing() {
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.attach_list_views(vec![verify_file("report.txt", 10)], vec![]);
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        ));
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "cond")
    });

    assert!(
        dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, msg)| msg == &crate::fl!("error-filtered-delete-unsupported-location")),
        "it should tell that it cannot be used in the Recycle Bin: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    assert!(setup.state.ui.pending_filtered_delete.is_empty());
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// When a folder is selected and a conditional delete is called, 1 scan job before the
/// confirmation is submitted, and the registered name and condition are put in the wait info.
#[test]
fn filtered_delete_of_a_folder_submits_a_scan() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let _dialogs = setup.attach_dialog_service();
    setup.attach_list_views(vec![verify_dir("sub")], vec![]);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "掃除")
    });

    assert_eq!(
        setup.state.ui.pending_filtered_delete.len(),
        1,
        "1 wait info of the scan job should be registered"
    );
    let pending = setup
        .state
        .ui
        .pending_filtered_delete
        .values()
        .next()
        .expect("it should be registered");
    assert_eq!(pending.query, "*.log");
    assert_eq!(pending.filter_name, "掃除");
}

/// A file selected directly in a conditional delete (#2240) carries the location the listing
/// attached (`relative_dir` of a recursive search) over to `rel_dir` — the confirmation screen
/// lines up `rel_dir\name`, so same-named files in different folders can be told apart (PR#2242
/// review P2).
///
/// Fails when: the source resolution is called with `Flat` as before, and the location is lost.
#[test]
fn filtered_delete_keeps_the_location_of_directly_selected_files() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::RelativeLocation;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    // As in a recursive search listing, same-named files from different folders are lined up with
    // their locations.
    let located = |dir: &str| {
        FileItem::new(
            "a.log".to_string(),
            std::path::PathBuf::from(format!(r"C:\test_dir\{dir}\a.log")),
            FileType::File,
            5,
            None,
            0,
        )
        .with_relative_dir(RelativeLocation::new(vec![std::sync::Arc::from(dir)], '\\'))
    };
    let mut setup = TestSetup::new();
    let _dialogs = setup.attach_dialog_service();
    attach_checked_items(&mut setup, vec![located("x"), located("y")], &[0, 1]);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "cond")
    });

    let job_id = *setup
        .state
        .ui
        .pending_filtered_delete
        .keys()
        .next()
        .expect("a scan should be submitted");
    notifier.wait_for_completion(file_op::COLLECT_FILTERED_DELETE);
    let scan = setup.state.ui.pending_filtered_delete[&job_id]
        .collected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut rel_dirs: Vec<Vec<String>> = scan.files.iter().map(|s| s.rel_dir.clone()).collect();
    rel_dirs.sort();
    assert_eq!(
        rel_dirs,
        vec![vec!["x".to_string()], vec!["y".to_string()]],
        "a directly selected file should also carry the listing's location (to tell same names apart on the confirmation screen)"
    );
}

/// A directly selected non-matching file is not included in the scan targets, and a folder is
/// expanded with the mask (the collection rule is the same as conditional copy / move, #1451).
///
/// Fails when: `a.txt` remains in the scan result (`collected.files`), or the matching files under
/// the folder do not appear.
#[test]
fn filtered_delete_does_not_keep_directly_selected_nonmatching_file() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    let _dialogs = setup.attach_dialog_service();
    setup
        .fs
        .mark_as_dir(std::path::PathBuf::from(r"C:\test_dir\sub"));
    setup.fs.set_directory_listing(
        std::path::PathBuf::from(r"C:\test_dir\sub"),
        vec![verify_file("x.log", 5), verify_file("y.txt", 5)],
    );
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", 10), verify_dir("sub")],
        &[0, 1],
    );
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_delete_filtered(s, w, "*.log", "cond")
    });

    let job_id = *setup
        .state
        .ui
        .pending_filtered_delete
        .keys()
        .next()
        .expect("a scan should be submitted");
    notifier.wait_for_completion(file_op::COLLECT_FILTERED_DELETE);

    let pending = &setup.state.ui.pending_filtered_delete[&job_id];
    let scan = pending
        .collected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    assert!(
        !scan.files.iter().any(|s| s.name == "a.txt"),
        "a directly selected non-matching file should not be included in the targets: {:?}",
        scan.files.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    assert!(
        scan.files
            .iter()
            .any(|s| s.name == "x.log" && s.rel_dir == vec!["sub".to_string()]),
        "the matching files under the folder do not appear: {:?}",
        scan.files
            .iter()
            .map(|s| (&s.name, &s.rel_dir))
            .collect::<Vec<_>>()
    );
    assert!(
        !scan.files.iter().any(|s| s.name == "y.txt"),
        "non-matching files under the folder should not be included in the targets"
    );
}

/// If the scan result is empty, the dialog is not shown regardless of the delete confirmation
/// setting. It only announces with a toast.
#[test]
fn filtered_delete_with_zero_matches_shows_no_confirm() {
    use crate::application::job_manager::FilteredDeleteScan;
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let pending = PendingFilteredDelete {
        collected: Arc::new(Mutex::new(FilteredDeleteScan::default())),
        filter_name: "cond".to_string(),
        query: "*.log".to_string(),
    };

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::on_filtered_delete_scan_complete(s, w, pending)
    });
    let _ = window;

    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "a confirmation must not be shown for 0 targets"
    );
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// Even if the delete confirmation setting is off, a conditional delete always asks for
/// confirmation (by design). The body contains the target count and the condition name.
#[test]
fn filtered_delete_confirms_even_when_confirmation_is_off() {
    use crate::application::job_manager::FilteredDeleteScan;
    use crate::domain::file_system::TransferSource;
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    write_confirmations(&setup, "before_delete = false\n");
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();

    let sources = TransferSource::all_from(
        vec![
            std::path::PathBuf::from(r"C:\test_dir\a.log"),
            std::path::PathBuf::from(r"C:\test_dir\b.log"),
        ],
        vec!["a.log".to_string(), "b.log".to_string()],
        &(setup.fs.clone() as std::sync::Arc<dyn crate::domain::FileSystem>),
    );
    let pending = PendingFilteredDelete {
        collected: Arc::new(Mutex::new(FilteredDeleteScan {
            files: sources,
            unfinished_count: 0,
        })),
        filter_name: "cond".to_string(),
        query: "*.log".to_string(),
    };

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::on_filtered_delete_scan_complete(s, w, pending)
    });

    let summary = dialogs
        .delete_confirm_summary
        .lock()
        .unwrap()
        .clone()
        .expect("it should ask regardless of the setting (a summary should be included)");
    let expected = crate::fl!(
        "confirmation-delete-filtered",
        name = "cond",
        query = "*.log",
        count = 2usize,
        skipped = 0usize
    );
    assert_eq!(
        summary, expected,
        "the body should contain the condition name and count"
    );
}

/// If accepted, only the files obtained by the scan are passed to the delete job, and the Undo's
/// ForwardDelete context is built from the same targets.
#[test]
fn filtered_delete_submits_only_scanned_files_with_undo_context() {
    use crate::application::job_manager::FilteredDeleteScan;
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferSource;
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete;

    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_delete_confirm_result(true);

    let expected_paths = vec![
        std::path::PathBuf::from(r"C:\test_dir\a.log"),
        std::path::PathBuf::from(r"C:\test_dir\b.log"),
    ];
    let sources = TransferSource::all_from(
        expected_paths.clone(),
        vec!["a.log".to_string(), "b.log".to_string()],
        &(setup.fs.clone() as std::sync::Arc<dyn crate::domain::FileSystem>),
    );
    let pending = PendingFilteredDelete {
        collected: Arc::new(Mutex::new(FilteredDeleteScan {
            files: sources,
            unfinished_count: 0,
        })),
        filter_name: "cond".to_string(),
        query: "*.log".to_string(),
    };

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::on_filtered_delete_scan_complete(s, w, pending)
    });
    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    assert!(
        setup.fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(paths) if {
                let mut got = paths.clone();
                let mut want = expected_paths.clone();
                got.sort();
                want.sort();
                got == want
            }
        )),
        "only the files obtained by the scan should be deleted: {:?}",
        setup.fs.get_calls()
    );

    // `notifier` only observes completion and does not drive `handle_file_op_complete` (the commit
    // to the Undo stack) (`CapturingFileOperationNotifier` is capture-only). By looking at the
    // `ForwardDelete` context registered at submission (`state.ui.undo.pending`), "what was
    // registered as the Undo target" can be checked even before the commit.
    use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
    let pending_ctx = setup
        .state
        .ui
        .undo
        .pending
        .values()
        .next()
        .expect("a ForwardDelete context should be registered");
    match pending_ctx {
        JobHistoryContext::ForwardDelete(pd) => {
            let mut got = pd.paths.clone();
            let mut want = expected_paths.clone();
            got.sort();
            want.sort();
            assert_eq!(got, want, "the Undo target should match the scan result");
        }
        _ => panic!("it should be a ForwardDelete context"),
    }
}

/// The setting toggle for whether the held filter also applies to operations (#2229). It flips on
/// every press and is saved to the config (reflected in the next `AppConfig` that is read).
///
/// Fails when: it does not flip, or it is not saved (nothing changes even on re-reading).
#[test]
fn toggling_held_filter_scope_flips_and_persists_the_setting() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    assert!(
        !setup
            .state
            .services
            .config_repository
            .as_ref()
            .unwrap()
            .load()
            .held_filter_scopes_operations(),
        "the default should be off"
    );

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_FILTER_HOLD_SCOPE as u32);
    assert!(res.is_some(), "it should be wired to the handler");
    assert!(
        setup
            .state
            .services
            .config_repository
            .as_ref()
            .unwrap()
            .load()
            .held_filter_scopes_operations(),
        "the 1st press should flip it on, and it should be saved"
    );

    ViewHandler::handle(window, &mut setup.state, menu::IDM_FILTER_HOLD_SCOPE as u32);
    assert!(
        !setup
            .state
            .services
            .config_repository
            .as_ref()
            .unwrap()
            .load()
            .held_filter_scopes_operations(),
        "the 2nd press should return it to off"
    );
}

/// The check mark display (`checked`) is linked to the setting's current value (#2229).
#[test]
fn held_filter_scope_menu_checkmark_follows_the_setting() {
    use crate::presentation::windows::window_state::StatusUiController;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let ctx = StatusUiController::menu_command_context(&setup.state);
    let cmd = crate::presentation::command_registry::by_id(menu::IDM_FILTER_HOLD_SCOPE)
        .expect("it should be registered in the registry");
    assert!(
        !(cmd.checked.expect("it should have a checked predicate"))(&ctx),
        "no check mark should appear when off by default"
    );

    ViewHandler::handle(window, &mut setup.state, menu::IDM_FILTER_HOLD_SCOPE as u32);
    let ctx = StatusUiController::menu_command_context(&setup.state);
    assert!(
        (cmd.checked.unwrap())(&ctx),
        "a check mark should appear after the toggle"
    );
}

// ─── Destination confirmation dialog (#1403) ────────────────────────────────────────

/// In 2 panes, `C` by default submits straight to the opposite pane without asking for the
/// destination, i.e. the **current behavior** (#1403).
///
/// What `a_copy_does_not_ask_by_default` looks at is the Yes / No confirmation; this one is the
/// input dialog. It pins down that `C` of a user who has not touched the settings does not stop at
/// a dialog every time.
#[test]
fn a_two_pane_copy_does_not_ask_for_the_destination_by_default() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "the destination input dialog was shown by default: {:?}",
        dialogs.transfer_dest_calls.lock().unwrap()
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "by default it should be submitted to the opposite pane as is"
    );
}

/// With the destination confirmation turned on, the input dialog appears even in 2 panes, and
/// **the initial value is the opposite pane's current folder** (#1403). Pressing Enter as is
/// (i.e. returning the initial value as it is) carries it to the same destination as the direct
/// submission.
///
/// The initial value is checked because it is the basis of "one Enter equals the current
/// behavior" — if the initial value were "its own current folder" as in 1 pane, Enter would turn
/// into a copy onto itself (a redundant transfer) and nothing would happen.
#[test]
fn a_two_pane_copy_asks_for_the_destination_when_opted_in() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    // The user presses Enter without editing (the on-conflict combo also stays at its initial
    // value).
    dialogs.push_transfer_dest_result(Some(("C:\\other_dir".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the destination input dialog should appear once: {calls:?}"
    );
    assert_eq!(calls[0].0, crate::fl!("toolbar-copy"), "the title is Copy");
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "the initial value should be the opposite pane's current folder"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted although it was confirmed with Enter"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    let dest = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CopyItems(_, dest) => Some(dest),
            _ => None,
        })
        .expect("the copy should reach the FS");
    assert_eq!(dest, std::path::PathBuf::from("C:\\other_dir"));
}

/// Gives the bookmark `C:\p` the alias `proj` (for the destination dialog tests of #2706).
fn register_proj_alias(setup: &TestSetup) {
    let folders = &setup.state.services.registered_folder_manager;
    folders.add("C:\\p".to_string());
    folders
        .set_alias(0, Some("proj".to_string()))
        .expect("proj is a spelling that can be an alias");
}

/// Typing a folder alias as the copy destination carries it **to the expanded location** (#2706).
/// Without expansion, `/proj\sub` would reach the FS as the root-relative `\proj\sub`. Surrounding
/// whitespace is dropped only for the expansion.
#[test]
fn a_transfer_destination_expands_a_folder_alias() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    register_proj_alias(&setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    dialogs.push_transfer_dest_result(Some((" /proj\\sub ".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted although the destination can be expanded: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    let dest = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CopyItems(_, dest) => Some(dest),
            _ => None,
        })
        .expect("the copy should reach the FS");
    assert_eq!(dest, std::path::PathBuf::from("C:\\p\\sub"));
}

/// An alias form that does not match (`/nosuch`) is **announced without submitting** (#2706). The
/// move target (Goto) falls back to root-relative, but for a destination the transfer job creates
/// a missing destination along with its parents, so `nosuch` would be silently created at the root
/// of the current drive.
#[test]
fn an_unmatched_alias_destination_is_refused_without_submitting() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, _notifier) = setup_for_transfer_capturing(&mut setup);
    register_proj_alias(&setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    dialogs.push_transfer_dest_result(Some(("/nosuch\\sub".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "a transfer was submitted to a destination with a non-matching alias"
    );
    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert!(
        errors.iter().any(|(_, message)| message.contains("nosuch")),
        "it should announce with the alias name attached: {errors:?}"
    );
}

/// The link creation destination also expands the alias (#2706). Of the 4 entry points, a
/// confirmation route separate from copy / move.
#[test]
fn a_link_destination_expands_a_folder_alias() {
    use crate::application::job_manager::file_op;
    use crate::domain::link::LinkMode;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    register_proj_alias(&setup);
    dialogs.push_create_link_result(Some(("/proj".to_string(), LinkMode::HardOrJunction)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_create_links(s, w)
    });

    notifier.wait_for_completion(file_op::CREATE_LINKS);
    let dir = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CreateLink(dir, ..) => Some(dir),
            _ => None,
        })
        .expect("the link creation should reach the FS");
    assert_eq!(dir, std::path::PathBuf::from("C:\\p"));
}

/// The destination for taking items out of an archive (partial extraction, `open_partial_extract`)
/// also expands the alias (#2706). It is the last confirmation route of the 4 entry points, and
/// without expansion it would write to `\proj\out`.
#[test]
fn a_partial_extract_destination_expands_a_folder_alias() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    register_proj_alias(&setup);
    open_an_archive_in_the_active_pane(&mut setup);
    dialogs.push_input_result(Some("/proj\\out".to_string()));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_extract_paths(s, w)
    });

    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the extraction was not submitted although the destination can be expanded: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    let dest = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CopyItems(_, dest) => Some(dest),
            _ => None,
        })
        .expect("the extraction should reach the FS as a copy");
    assert_eq!(dest, std::path::PathBuf::from("C:\\p\\out"));
}

// ---------------------------------------------------------------------------------------------
// Link creation (#1342)
// ---------------------------------------------------------------------------------------------

/// Link creation **always** opens the destination input dialog, the initial value is the opposite
/// pane's current folder, and the initial type is a symbolic link (#1342).
///
/// Unlike copy (#1403), it opens even when `ask_transfer_destination` is off by default — there
/// is a row for choosing the type, so there is no route that submits without asking. The initial
/// value is the opposite pane for the same reason as copy (one Enter means "create it over
/// there").
#[test]
fn create_link_opens_the_dialog_with_the_other_pane_as_destination() {
    use crate::application::job_manager::file_op;
    use crate::domain::link::{LinkKind, LinkMode};
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    // The user does not edit the destination, changes only the type to "Hard link / Junction", and
    // presses Enter.
    dialogs.push_create_link_result(Some((
        "C:\\other_dir".to_string(),
        LinkMode::HardOrJunction,
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_create_links(s, w)
    });

    let calls = dialogs.create_link_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the destination input dialog should appear once: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("cmd-create-link"),
        "the title is Create Link"
    );
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "the initial value should be the opposite pane's current folder"
    );
    assert_eq!(
        calls[0].2,
        LinkMode::Symbolic { relative: false },
        "the initial type is a symbolic link (absolute)"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the link creation was not submitted although it was confirmed with Enter"
    );
    notifier.wait_for_completion(file_op::CREATE_LINKS);
    let created = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CreateLink(dir, name, target, kind) => Some((dir, name, target, kind)),
            _ => None,
        })
        .expect("the link creation should reach the FS");
    assert_eq!(
        created,
        (
            std::path::PathBuf::from("C:\\other_dir"),
            "a.txt".to_string(),
            std::path::PathBuf::from("C:\\test_dir\\a.txt"),
            LinkKind::Hard,
        ),
        "the destination is the input value, the name is the source's name, and the type is the dialog's choice (a hard link, since it is a file)"
    );
}

/// When the destination is edited and confirmed, it is created **in the place that was written**
/// (the same core point as #1403 for copy).
#[test]
fn an_edited_link_destination_is_where_the_link_lands() {
    use crate::application::job_manager::file_op;
    use crate::domain::link::{LinkKind, LinkMode};
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    dialogs.push_create_link_result(Some((
        "C:\\elsewhere".to_string(),
        LinkMode::Symbolic { relative: true },
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_create_links(s, w)
    });

    notifier.wait_for_completion(file_op::CREATE_LINKS);
    let created = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::CreateLink(dir, _, _, kind) => Some((dir, kind)),
            _ => None,
        })
        .expect("the link creation should reach the FS");
    assert_eq!(
        created,
        (
            std::path::PathBuf::from("C:\\elsewhere"),
            LinkKind::Symbolic { relative: true }
        ),
        "the edited destination and the type including the relative check should reach the FS"
    );
}

/// If the dialog is closed, nothing is submitted.
#[test]
fn a_cancelled_link_dialog_submits_nothing() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, _notifier) = setup_for_transfer_capturing(&mut setup);
    dialogs.push_create_link_result(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_create_links(s, w)
    });

    assert_eq!(dialogs.create_link_calls.lock().unwrap().len(), 1);
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was canceled"
    );
    assert!(
        !setup
            .fs
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CreateLink(..))),
        "it reached the FS although it was canceled"
    );
}

/// If the source is not a local real-entity path, it is refused **before the dialog is opened**
/// (#1342).
///
/// A synthetic cloud path (`gdrive://…`) has `is_absolute()` false on Windows and cannot be the
/// target of an OS link. Refusing after opening the dialog would mean being told "cannot create"
/// after finishing typing the destination. The toast itself cannot be observed from the test
/// (`ToastManager` is `None` in tests), so it is measured by the dialog not being open and by
/// there being no submission.
#[test]
fn create_link_refuses_non_local_sources_before_opening_the_dialog() {
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\other_dir");
    let dialogs = setup.attach_dialog_service();
    setup.attach_list_views(
        vec![FileItem::new(
            "cloud.txt".to_string(),
            std::path::PathBuf::from("gdrive://1AbC"),
            FileType::File,
            0,
            None,
            0,
        )],
        vec![],
    );
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    dialogs.push_create_link_result(Some((
        "C:\\other_dir".to_string(),
        crate::domain::link::LinkMode::HardOrJunction,
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_create_links(s, w)
    });

    assert!(
        dialogs.create_link_calls.lock().unwrap().is_empty(),
        "the dialog must not be opened for a non-local source"
    );
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// When the destination is edited and confirmed, it is carried **to the place that was written**
/// (the core point of #1403).
///
/// The destination that reaches the FS must be the typed `C:\elsewhere`, not the opposite pane's
/// current folder (`C:\other_dir`). If it falls back to the current folder of the pane the initial
/// value was taken from, the edit is silently ignored. Move takes the same route, so this one is
/// measured with `is_move`.
#[test]
fn an_edited_destination_sends_the_transfer_where_it_was_typed() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    dialogs.push_transfer_dest_result(Some(("C:\\elsewhere".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, true, TransferPlacement::Flat)
    });

    assert_eq!(
        dialogs.transfer_dest_calls.lock().unwrap().len(),
        1,
        "the destination input dialog did not appear"
    );
    assert!(setup.state.ui.processing_tasks_count > 0);
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    let (srcs, dest) = setup
        .fs
        .get_calls()
        .into_iter()
        .find_map(|c| match c {
            CallLog::MoveItems(srcs, dest) => Some((srcs, dest)),
            _ => None,
        })
        .expect("the move should reach the FS");
    assert_eq!(srcs, vec![std::path::PathBuf::from("C:\\test_dir\\a.txt")]);
    assert_eq!(
        dest,
        std::path::PathBuf::from("C:\\elsewhere"),
        "it was carried to the opposite pane instead of the typed destination"
    );
}

/// If the destination pane has disappeared between the post and the dispatch, **it does nothing
/// without opening** (PR #2059 review).
///
/// `ShowModalDialog` is posted to the end of the queue, so a `2` (switching to 1 pane) typed right
/// after `C` can be processed first. If the dispatch side then looks up the pane at index 1
/// directly, it fails out of range, and if it substitutes another pane it submits to a place
/// different from where the key was pressed. This pins down that neither happens and it returns
/// quietly.
#[test]
fn a_destination_prompt_whose_pane_vanished_before_delivery_opens_nothing() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::{
        FileOperationController, PaneLifecycleController,
    };

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    dialogs.push_transfer_dest_result(Some(("C:\\other_dir".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        // Post (the dispatch happens after leaving the closure).
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat);
        // Return to 1 pane before the dispatch, i.e. the destination pane (index 1) disappears.
        PaneLifecycleController::set_dual_mode(s, false, w);
        assert_eq!(s.ui.pane_manager.panes.len(), 1);
    });

    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "the input dialog was opened with the vanished pane as the destination: {:?}",
        dialogs.transfer_dest_calls.lock().unwrap()
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "a transfer was submitted although the context at the time of the press is gone"
    );
}

/// Canceling the destination input dialog **submits nothing** (#1403).
///
/// Unlike the direct-submission route, the processing that builds the transfer follows the dialog.
/// If a cancel flows into it, the transfer to the opposite pane happens "although it was
/// declined".
#[test]
fn cancelling_the_destination_prompt_submits_nothing() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    dialogs.push_transfer_dest_result(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert_eq!(
        dialogs.transfer_dest_calls.lock().unwrap().len(),
        1,
        "the destination input dialog did not appear"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "a transfer was submitted although it was canceled"
    );
    assert!(
        setup
            .fs
            .get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CopyItems(..) | CallLog::MoveItems(..))),
        "a transfer reached the FS although it was canceled: {:?}",
        setup.fs.get_calls()
    );
}

// ─── Per-transfer conflict policy (#2017) ────────────────────────────────────────────

/// Writes `[confirmations]` and `[file_operations]` at the same time (the 2-section version of
/// [`write_confirmations`]).
///
/// The unattended mode is resolved from the `ConfigRepository` just before submission
/// (`transfer_policy`), not from the `AppConfig` of `WindowState::new`, so this too is written to
/// the file.
fn write_confirmations_and_unattended(setup: &TestSetup, confirmations: &str, unattended: &str) {
    std::fs::write(
        setup._config_file.path(),
        format!(
            "[confirmations]\n{confirmations}\n[file_operations]\nunattended = \"{unattended}\"\n"
        ),
    )
    .expect("the config file should be writable");
}

/// The conflict policy chosen in the destination input dialog **reaches the job's resolver as it
/// is** (the core point of #2017).
///
/// The setting stays at "Ask", and "Keep the newer one" is chosen only in the dialog. What it
/// reaches is the `ConflictResolver::unattended()` that the FS receives — whether the value comes
/// from the setting or from the dialog's choice, this is the one form that reaches the job, so
/// which of the two won is measured here.
#[test]
fn a_policy_chosen_in_the_destination_prompt_reaches_the_job() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::domain::job_ui::UnattendedPolicy;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = true", "off");
    dialogs.push_transfer_dest_result(Some((
        "C:\\other_dir".to_string(),
        Some(UnattendedPolicy::KeepNewer),
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[Some(UnattendedPolicy::KeepNewer)],
        "the policy chosen in the dialog did not reach the FS"
    );
}

/// Choosing "Ask" in the dialog **lets that one transfer opt out of the setting's unattended
/// mode** (#2017).
///
/// A form in which the override works in only one direction — overriding only `Some` and falling
/// back to the setting for `None` — can easily be built, so the reverse direction is measured too.
/// Move takes the same route, so it uses `is_move`.
#[test]
fn choosing_ask_in_the_prompt_overrides_the_unattended_setting() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = true", "skip");
    dialogs.push_transfer_dest_result(Some(("C:\\other_dir".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, true, TransferPlacement::Flat)
    });

    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[None],
        "the setting's unattended mode reached the job although \"Ask\" was chosen"
    );
}

/// The combo's initial value is the current value of the setting `[file_operations] unattended`
/// (#2017).
///
/// If the initial value does not come from the setting, a user of the unattended mode gets, with
/// one Enter, a result different from the current behavior (always "Ask").
#[test]
fn the_destination_prompt_starts_from_the_unattended_setting() {
    use crate::domain::file_system::TransferPlacement;
    use crate::domain::job_ui::UnattendedPolicy;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = true", "keep-both");
    dialogs.push_transfer_dest_result(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the destination input dialog should appear once: {calls:?}"
    );
    assert_eq!(
        calls[0].2,
        Some(UnattendedPolicy::KeepBoth),
        "the combo's initial value is not the setting's unattended mode"
    );
}

/// The verification row of the destination input appears as "after the copy" for a copy (the
/// initial value is the setting `verify_after_copy`) and as "before deleting the source" for a
/// move (the initial value is the setting `verify_after_move`) (#1387 / #2621).
///
/// Fails when: the setting's value does not reach the initial value, the direction and the kind of
/// row disagree, or the copy and move settings get mixed (here both are not set; for each
/// direction only one is set to tell them apart).
#[test]
fn the_destination_prompt_offers_verify_row_per_direction() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow;
    use crate::presentation::windows::window_state::FileOperationController;

    for (is_move, key, expected) in [
        (
            false,
            "verify_after_copy",
            Some(TransferVerifyRow::Copy(true)),
        ),
        (
            true,
            "verify_after_move",
            Some(TransferVerifyRow::Move(true)),
        ),
        // Even if only the key of the other side is set, the initial value for this direction stays
        // false.
        (
            false,
            "verify_after_move",
            Some(TransferVerifyRow::Copy(false)),
        ),
        (
            true,
            "verify_after_copy",
            Some(TransferVerifyRow::Move(false)),
        ),
    ] {
        let mut setup = TestSetup::new();
        let dialogs = setup_for_transfer(&mut setup);
        std::fs::write(
            setup._config_file.path(),
            format!(
                "[confirmations]
ask_transfer_destination = true
[file_operations]
{key} = true
"
            ),
        )
        .expect("the config file should be writable");
        dialogs.push_transfer_dest_result(None);

        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_transfer_paths(s, w, is_move, TransferPlacement::Flat)
        });

        assert_eq!(
            *dialogs.transfer_dest_verify_calls.lock().unwrap(),
            vec![expected],
            "is_move={is_move} key={key}"
        );
    }
}

/// The **answer** to the verification in the destination input becomes the policy of that one
/// transfer (#1387 / #2621). An answer opposite to the setting is returned in both the copy and
/// move directions, and the record of the submitted transfer (the value a retry from the listing
/// inherits, i.e. the policy at submission time) is examined.
///
/// Fails when: the answer is not mapped to the policy (the setting's value is used as is), or the
/// move answer goes into the copy-side flag (or the reverse).
#[test]
fn the_verify_answer_overrides_the_setting_for_that_transfer() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    for (is_move, setting, answer) in [
        (false, false, true),
        (false, true, false),
        (true, false, true),
        (true, true, false),
    ] {
        let key = if is_move {
            "verify_after_move"
        } else {
            "verify_after_copy"
        };
        let mut setup = TestSetup::new();
        let dialogs = setup_for_transfer(&mut setup);
        std::fs::write(
            setup._config_file.path(),
            format!(
                "[confirmations]
ask_transfer_destination = true
[file_operations]
{key} = {setting}
"
            ),
        )
        .expect("the config file should be writable");
        *dialogs.transfer_dest_verify_answer.lock().unwrap() = Some(answer);
        dialogs.push_transfer_dest_result(Some(("C:\\other_dir".to_string(), None)));

        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_transfer_paths(s, w, is_move, TransferPlacement::Flat)
        });

        let recorded: Vec<bool> = setup
            .state
            .ui
            .pending_transfer_report
            .values()
            .map(|p| p.verify)
            .collect();
        assert_eq!(
            recorded,
            vec![answer],
            "is_move={is_move} setting={setting} answer={answer}"
        );
    }
}

/// The default 2-pane `C`, which shows no dialog, submits **with the setting's unattended mode as
/// before** (the direct-submission route was not broken in #2017).
#[test]
fn an_immediate_two_pane_copy_still_follows_the_unattended_setting() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::domain::job_ui::UnattendedPolicy;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "skip");

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "the destination input dialog was shown by default"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[Some(UnattendedPolicy::Skip)],
        "the setting's unattended mode did not reach the job on the direct-submission route"
    );
}

// ─── Copy / move under another name (#1473) ─────────────────────────────────────────────

/// `copy-as` opens the destination input dialog **even in 2 panes with the destination
/// confirmation off**, and puts the source item's name in the initial value of the name field (the
/// core point of #1473).
///
/// Fails when: it goes through the direct-submission branch and `transfer_dest_calls` is empty
/// (there is no place to ask for the name), `calls[0].3` is not `Some("a.txt")` (the source name
/// does not sit in the initial value), or the title stays that of a plain copy.
#[test]
fn copy_as_opens_the_prompt_in_dual_pane_without_the_setting() {
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "off");
    dialogs.push_transfer_dest_result(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_as(s, w, false)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the destination input dialog should appear once: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("cmd-edit-copy-as"),
        "the title is Copy As"
    );
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "the initial value is the opposite pane's current folder"
    );
    assert_eq!(
        calls[0].3.as_deref(),
        Some("a.txt"),
        "the initial value of the name field is the source item's name"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was canceled"
    );
}

/// The destination input dialog of a plain `C` **does not show** the name field (#1473 does not
/// leak into a plain copy).
///
/// Fails when: `calls[0].3` is `Some` via `handle_transfer_paths` (leaving room for an unintended
/// rename through a typo).
#[test]
fn a_plain_copy_prompt_carries_no_rename() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = true", "off");
    dialogs.push_transfer_dest_result(None);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the destination input dialog should appear once: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("toolbar-copy"),
        "the title is a plain copy"
    );
    assert_eq!(calls[0].3, None, "the name field leaked into a plain copy");
}

/// Pressing `copy-as` with a selection of 2 or more items **refuses and announces it**, and does
/// not open the dialog (#1473).
///
/// Fails when: `error_calls` is 0 (it silently does nothing, or silently carries only the first
/// item), or the destination input dialog opens (it asks without any means of distributing names
/// to 2 items).
#[test]
fn copy_as_with_two_items_is_refused_with_a_message() {
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    let mk = |name: &str| {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\test_dir\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    };
    attach_checked_items(&mut setup, vec![mk("a.txt"), mk("b.txt")], &[0, 1]);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_as(s, w, false)
    });

    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert_eq!(
        errors.len(),
        1,
        "it should announce that only 1 item is allowed: {errors:?}"
    );
    assert_eq!(errors[0].1, crate::fl!("error-transfer-as-single-only"));
    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "the destination input dialog was opened although it was refused"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was refused"
    );
}

/// The new name typed in the dialog **reaches the FS's `dest_names` as it is** (the core point of
/// #1473).
///
/// The observation point is the `dest_names` that the mock FS receives in `copy_items_partial` —
/// whether from the setting or from the dialog, this is the one form that reaches the job, and it
/// goes through the same opening as the flatten copy of #1479.
///
/// Fails when: it is submitted without putting it in `dest_name` (it is carried under the original
/// name), or `is_redundant_transfer` stops it by treating it as the same name.
#[test]
fn a_new_name_entered_in_the_prompt_reaches_the_job() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "off");
    dialogs.push_transfer_dest_result_named(Some((
        "C:\\other_dir".to_string(),
        None,
        Some("b.txt".to_string()),
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_as(s, w, false)
    });

    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the transfer was not submitted"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
        &[vec![Some("b.txt".to_string())]],
        "the name typed in the dialog did not reach the FS"
    );
}

/// For a move too, the new name reaches the FS through the same route (the only difference being
/// `is_move`) (#1473).
#[test]
fn move_as_carries_the_new_name_too() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "off");
    dialogs.push_transfer_dest_result_named(Some((
        "C:\\other_dir".to_string(),
        None,
        Some("moved.txt".to_string()),
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_as(s, w, true)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls[0].0,
        crate::fl!("cmd-edit-move-as"),
        "the title is Move As"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert_eq!(
        setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
        &[vec![Some("moved.txt".to_string())]],
        "the new name did not reach the FS in a move"
    );
}

/// If the name field is confirmed as the same as the source or left empty, it is submitted **as a
/// plain copy** (#1473).
///
/// Fails when: the same name as the source or an empty string lands in `dest_name` (an empty one
/// goes off to create a "nameless item" on the FS), or it stops without submitting (changing only
/// the destination and leaving the name as is is a legitimate use).
#[test]
fn an_unchanged_or_empty_name_keeps_the_source_name() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::FileOperationController;

    for typed in ["a.txt", ""] {
        let mut setup = TestSetup::new();
        let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
        write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "off");
        dialogs.push_transfer_dest_result_named(Some((
            "C:\\other_dir".to_string(),
            None,
            Some(typed.to_string()),
        )));

        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_transfer_as(s, w, false)
        });

        assert!(
            setup.state.ui.processing_tasks_count > 0,
            "{typed:?}: the transfer was not submitted"
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);
        assert_eq!(
            setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
            &[vec![None]],
            "{typed:?}: it should be carried under the source's name"
        );
    }
}

/// If a spelling that cannot be a name is typed at the destination, it is **refused without
/// submitting** (#1473).
///
/// Fails when: it is put in `dest_name` and submitted without going through
/// `is_generatable_name` (a transfer to the local side fails on the new name of
/// `IFileOperation::CopyItem`), or it silently carries under the original name (discarding the
/// name the user explicitly gave).
#[test]
fn an_ungeneratable_new_name_is_refused_before_submission() {
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations_and_unattended(&setup, "ask_transfer_destination = false", "off");
    dialogs.push_transfer_dest_result_named(Some((
        "C:\\other_dir".to_string(),
        None,
        Some("a*b.txt".to_string()),
    )));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_as(s, w, false)
    });

    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert_eq!(
        errors.len(),
        1,
        "it should announce an invalid name: {errors:?}"
    );
    assert_eq!(
        errors[0].1,
        crate::fl!("error-invalid-file-name", name = "a*b.txt"),
        "the refusal text is an invalid file name (with the typed name): {errors:?}"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was refused"
    );
    assert!(
        setup.fs.transfer_dest_names.lock().unwrap().is_empty(),
        "a transfer reached the FS although it was refused"
    );
}

// ─── Lift the contents of a folder (#1439) ───────────────────────────────────

/// Places the listing's active pane on `dir` and checks 1 selected folder (`sub`).
fn setup_for_lift(setup: &mut TestSetup) -> Arc<MockDialogService> {
    use crate::presentation::windows::window_state::{FocusedPane, NavigationController};

    let dialogs = setup.attach_dialog_service();
    NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("the active pane should be movable to the current folder");
    attach_checked_items(setup, vec![verify_dir("sub")], &[0]);
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    dialogs
}

/// `lift-contents` is wired to the actual handler from the id where the menu / palette / key
/// bindings converge (#1439). Fails when: only the id is added and the dispatch arm is forgotten
/// (it appears in `HANDLED_ID_TABLES` but does nothing when run).
#[test]
fn lift_contents_is_dispatched_to_its_handler() {
    let mut setup = TestSetup::new();
    let dialogs = setup_for_lift(&mut setup);
    dialogs.push_confirm_result(true);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_EDIT_LIFT_CONTENTS as u32)
    });

    assert!(res.is_some(), "it should be wired to the handler");
    assert_eq!(
        dialogs.confirm_calls.lock().unwrap().len(),
        1,
        "the lift should always ask for confirmation"
    );
}

/// The lift (#1439) is listed in `MARK_CONSUMING_COMMANDS` as **fixed to the listing**
/// (`ListOnly`).
///
/// The target is always the selection in the active pane's listing (`pane_selection_entries`), and
/// it does not change even when the focus has moved to the tree — with `FollowsFocus`, running it
/// from the command palette while the tree is selected would lift the unmarked cursor row as is.
#[test]
fn lift_contents_consumes_marks_list_only() {
    use crate::presentation::command_handler::MarkTarget;

    assert!(
        super::MARK_CONSUMING_COMMANDS
            .iter()
            .any(|(id, target)| *id == menu::IDM_EDIT_LIFT_CONTENTS
                && *target == MarkTarget::ListOnly),
        "the lift should be in the table as (IDM_EDIT_LIFT_CONTENTS, MarkTarget::ListOnly)"
    );
}

/// The lift **always asks for confirmation regardless of the setting** (#1439). Even with
/// "Confirm move" left off, it asks with the wording of `confirm-lift-title`, and if accepted, it
/// is submitted as a move.
///
/// Fails when: it shows no confirmation by following the default (off) of `before_move`, or the
/// wording stays that of a plain move (`confirm-transfer-move*`).
#[test]
fn lift_contents_confirms_regardless_of_settings_and_submits_a_move() {
    use crate::application::job_manager::file_op;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_lift(&mut setup);
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_confirm_result(true);

    let window = HWND(std::ptr::null_mut());
    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });
    let _ = window;

    let calls = dialogs.confirm_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "the confirmation dialog did not appear: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("confirm-lift-title"),
        "the heading is not the wording dedicated to the lift"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "the move was not submitted although it was accepted"
    );
}

/// If not accepted, nothing is submitted (#1439; the same convention as the other transfer
/// confirmations).
#[test]
fn lift_contents_submits_nothing_when_the_confirmation_is_refused() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_lift(&mut setup);
    // No return value is queued, i.e. the mock's default `false` (decline).

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });

    assert_eq!(
        dialogs.confirm_calls.lock().unwrap().len(),
        1,
        "the confirmation dialog did not appear"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was refused"
    );
}

/// Puts a folder row selected in a Shell listing (`shell:Desktop`) (#2414). The row's display name
/// is made different from the end of the path (the display names of a Shell listing follow hidden
/// extensions and `desktop.ini`).
fn setup_for_shell_lift(setup: &mut TestSetup, rows: &[&str]) -> Arc<MockDialogService> {
    use crate::presentation::windows::window_state::FocusedPane;

    let dialogs = setup.attach_dialog_service();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::from_shell(
            "::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string(),
        ));
    let items: Vec<FileItem> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            FileItem::new(
                format!("表示名{i}"),
                std::path::PathBuf::from(row),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect();
    let checked: Vec<i32> = (0..rows.len() as i32).collect();
    attach_checked_items(setup, items, &checked);
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    dialogs
}

/// A lift from a Shell listing carries to **the row's parent**, not the current location
/// (`::{GUID}`) (#2414).
///
/// The observation is the Undo context registered at submission (it holds the destination directory
/// and the destination FS). Fails when: the destination is passed as the current location
/// (`::{B4BFCC3A…}`) as is, the destination FS is the pane's `ShellFileSystem`, or there is no
/// branch for Shell listings and it is refused as not writable, never reaching submission.
#[test]
fn lift_contents_in_a_shell_listing_moves_into_the_rows_parent() {
    use crate::domain::file_system::is_same_filesystem;
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_shell_lift(
        &mut setup,
        &[r"C:\Users\u\Desktop\a", r"C:\Users\u\Desktop\b"],
    );
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_confirm_result(true);

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });

    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert!(
        errors.is_empty(),
        "there is no reason to refuse: {errors:?}"
    );
    let pending = setup
        .state
        .ui
        .undo
        .pending
        .values()
        .find_map(|ctx| match ctx {
            JobHistoryContext::ForwardTransfer(p) => Some(p),
            _ => None,
        })
        .expect("the lift (move) should be submitted and register the Undo context");
    assert!(pending.is_move);
    assert_eq!(
        pending.dest_dir,
        std::path::PathBuf::from(r"C:\Users\u\Desktop"),
        "the destination is the row's parent (the real desktop)"
    );
    assert!(
        is_same_filesystem(
            pending.dest_fs.as_ref(),
            setup.state.services.file_system.as_ref()
        ),
        "the destination FS is the local FS"
    );
}

/// `shell:Desktop` mixes the user's and the public desktops. A selection whose parents are split
/// has no single destination, so it is refused without showing a confirmation (#2414). Fails when:
/// it silently carries to the parent of the first row.
#[test]
fn lift_contents_in_a_shell_listing_refuses_rows_from_different_folders() {
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_shell_lift(
        &mut setup,
        &[r"C:\Users\u\Desktop\a", r"C:\Users\Public\Desktop\b"],
    );

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });

    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert_eq!(
        errors.len(),
        1,
        "it should announce the split parents: {errors:?}"
    );
    assert_eq!(errors[0].1, crate::fl!("error-lift-scattered"));
    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "the confirmation dialog was shown although it was refused"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was refused"
    );
}

/// If anything other than folders is mixed into the selection, it is refused (#1439).
///
/// Fails when: files are silently excluded without an error, or everything including folders is
/// submitted (the lift is an operation that expands the contents of a folder, so it has no meaning
/// for files).
#[test]
fn lift_contents_refuses_a_selection_that_is_not_all_folders() {
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    use crate::presentation::windows::window_state::NavigationController;
    NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("the active pane should be movable to the current folder");
    attach_checked_items(
        &mut setup,
        vec![verify_dir("sub"), verify_file("a.txt", 0)],
        &[0, 1],
    );
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });

    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert_eq!(
        errors.len(),
        1,
        "it should announce that only folders are allowed: {errors:?}"
    );
    assert_eq!(errors[0].1, crate::fl!("error-lift-folders-only"));
    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "the confirmation dialog was shown although it was refused"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "it was submitted although it was refused"
    );
}

// ─── The gatekeeper for when an operation command arrives with no marks (#1484) ─────────────────

/// Every id in the table **exists and is actually dispatched** (#1484).
///
/// A mere spelling mistake fails compilation, but "an unwired id known only to the gatekeeper" does
/// not fail — that id appears in neither the menu nor the keys, so the gatekeeper is a permanent
/// no-op. It is measured with the same input as #1197's `every_command_id_reaches_a_handler`
/// (`HANDLED_ID_TABLES`).
#[test]
fn every_mark_consuming_command_is_defined_and_dispatched() {
    let handled: std::collections::HashSet<usize> = super::HANDLED_ID_TABLES
        .iter()
        .flat_map(|ids| ids.iter().copied())
        .collect();

    for (id, _) in super::MARK_CONSUMING_COMMANDS {
        let name = menu::ALL_MENU_IDS
            .iter()
            .find(|&&(_, defined)| defined == *id)
            .map(|&(name, _)| name)
            .unwrap_or_else(|| panic!("id={id} is not a defined IDM_*"));
        assert!(
            handled.contains(id),
            "{name} is dispatched from no handler (an id known only to the gatekeeper)"
        );
    }
}

/// The table has no duplicates (#1484). Duplicates do not change behavior, but a leftover that was
/// forgotten to be removed when the kinds are reorganized would remain as is.
#[test]
fn the_mark_consuming_table_has_no_duplicates() {
    let unique: std::collections::BTreeSet<usize> = super::MARK_CONSUMING_COMMANDS
        .iter()
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(unique.len(), super::MARK_CONSUMING_COMMANDS.len());
}

/// Commands **not listed** in the table are not caught by the gatekeeper (#1484).
///
/// "Open", "Show info" and "Copy path" do not target the mark set, so even with `Nothing` chosen
/// they must keep working as before. This is a check in the **direction that fails when too much is
/// added to the table**, and looks at the opposite side from
/// `every_mark_consuming_command_is_defined_and_dispatched` (whether the listed ids exist).
#[test]
fn read_only_and_cursor_commands_stay_out_of_the_table() {
    for (name, id) in [
        ("IDM_FILE_EXECUTE", menu::IDM_FILE_EXECUTE),
        ("IDM_FILE_VIEW", menu::IDM_FILE_VIEW),
        ("IDM_FILE_EDIT", menu::IDM_FILE_EDIT),
        ("IDM_FILE_INFO", menu::IDM_FILE_INFO),
        ("IDM_COPY_PATH", menu::IDM_COPY_PATH),
        ("IDM_COPY_NAME", menu::IDM_COPY_NAME),
        ("IDM_CLIPBOARD_PASTE", menu::IDM_CLIPBOARD_PASTE),
        ("IDM_PASTE_INTO_FOLDER", menu::IDM_PASTE_INTO_FOLDER),
        ("IDM_EDIT_RENAME_INLINE", menu::IDM_EDIT_RENAME_INLINE),
        ("IDM_SELECT_TOGGLE", menu::IDM_SELECT_TOGGLE),
        ("IDM_EDIT_UNDO", menu::IDM_EDIT_UNDO),
        ("IDM_EDIT_UNDO_HISTORY", menu::IDM_EDIT_UNDO_HISTORY),
    ] {
        assert!(
            !super::MARK_CONSUMING_COMMANDS
                .iter()
                .any(|(cmd, _)| *cmd == id),
            "{name} does not target the mark set, so it is not listed in the gatekeeper"
        );
    }
}

/// The derived transfer and delete commands are listed in the table as **following the focus**
/// (#2271).
///
/// All of them take their target from `selection_operation_items` / `selection_sources_inner`
/// (which branch on `last_focused_pane`). Fails when: one drops out of the table (even with
/// `nothing` / `mark`, the cursor row is carried or deleted without marks), or it is classified as
/// `ListOnly` (an operation pressed in the tree silently dies at the gatekeeper).
#[test]
fn derived_transfer_and_delete_commands_follow_focus() {
    use crate::presentation::command_handler::MarkTarget;

    for (name, id) in [
        ("IDM_EDIT_COPY_FLATTEN", menu::IDM_EDIT_COPY_FLATTEN),
        ("IDM_EDIT_MOVE_FLATTEN", menu::IDM_EDIT_MOVE_FLATTEN),
        ("IDM_EDIT_COPY_AS", menu::IDM_EDIT_COPY_AS),
        ("IDM_EDIT_MOVE_AS", menu::IDM_EDIT_MOVE_AS),
        ("IDM_EDIT_COPY_FILTERED", menu::IDM_EDIT_COPY_FILTERED),
        ("IDM_EDIT_MOVE_FILTERED", menu::IDM_EDIT_MOVE_FILTERED),
        ("IDM_EDIT_COPY_EXCLUDING", menu::IDM_EDIT_COPY_EXCLUDING),
        ("IDM_EDIT_MOVE_EXCLUDING", menu::IDM_EDIT_MOVE_EXCLUDING),
        ("IDM_EDIT_DELETE_FILTERED", menu::IDM_EDIT_DELETE_FILTERED),
    ] {
        assert!(
            super::MARK_CONSUMING_COMMANDS
                .iter()
                .any(|(cmd, target)| *cmd == id && *target == MarkTarget::FollowsFocus),
            "{name} should be in the table as (_, MarkTarget::FollowsFocus)"
        );
    }
}

/// **Every** id whose name starts with `IDM_EDIT_COPY` / `IDM_EDIT_MOVE` / `IDM_EDIT_DELETE` /
/// `IDM_EDIT_CUT` / `IDM_TRANSFER_` is listed in the table (#2271).
///
/// #2271 was the form where derived transfer and delete commands (flatten copy, copy under another
/// name, conditional, exclusion) were added later and forgotten in the table. The ids with these
/// prefixes are so far, without exception, verbs that "carry / delete the mark set", so adding a
/// derived command **named with this prefix** and forgetting to list it fails here. Operations
/// added under a different prefix (`IDM_FILE_*` / `IDM_DIR_*`, etc.) are not watched — whoever adds
/// them lists them in the table. If a derived command that is not to be listed is added under this
/// prefix, write the reason and add an exclusion here.
#[test]
fn every_edit_transfer_and_delete_id_is_gated() {
    let gated: std::collections::HashSet<usize> = super::MARK_CONSUMING_COMMANDS
        .iter()
        .map(|(id, _)| *id)
        .collect();
    let mut seen = 0;
    for &(name, id) in menu::ALL_MENU_IDS {
        if [
            "IDM_EDIT_COPY",
            "IDM_EDIT_MOVE",
            "IDM_EDIT_DELETE",
            "IDM_EDIT_CUT",
            "IDM_TRANSFER_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        {
            seen += 1;
            assert!(
                gated.contains(&id),
                "{name} is a transfer / delete verb but is not in the gatekeeper's table"
            );
        }
    }
    // If the prefix matching turns into a no-op, nothing is checked and the test goes green (for
    // example when the shape of the names in `ALL_MENU_IDS` changed).
    assert!(
        seen >= 18,
        "only {seen} ids matched the prefix (the matching is a no-op)"
    );
}

/// For the gatekeeper tests, builds a `TestSetup` that has a config file with `[confirmations]`
/// written.
///
/// **The config is written to a real file.** The `AppConfig` passed to `WindowState::new` is used
/// only for the restore at startup; what `WindowState::confirmation_policy` reads is the
/// `ConfigRepository` (i.e. the file). If these are mixed up, the test goes green although the
/// setting never arrived.
fn setup_with_unmarked_action(action: &str) -> TestSetup {
    let setup = TestSetup::new();
    write_confirmations(&setup, &format!("unmarked_action = \"{action}\"\n"));
    assert_eq!(
        setup.state.confirmation_policy().unmarked,
        crate::domain::confirm_policy::UnmarkedAction::from_config_str(Some(action)),
        "the setting did not arrive via the repository"
    );
    setup
}

/// Installs items in the listing and puts the focus on the listing's `focused` row. `checked` are
/// the checked rows.
fn seed_list_for_gate(setup: &mut TestSetup, items: Vec<FileItem>, focused: i32, checked: &[i32]) {
    use crate::presentation::windows::window_state::FocusedPane;

    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(items)));
    *view.selected_index.lock().unwrap() = Some(focused);
    *view.checked_indices.lock().unwrap() = checked.to_vec();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
}

/// The checked rows of the listing (in display order).
fn checked_rows(setup: &TestSetup) -> Vec<i32> {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .list_view
        .as_ref()
        .expect("a listing should be installed")
        .get_selected_item_indices()
}

fn two_files() -> Vec<FileItem> {
    ["a.txt", "b.txt"]
        .into_iter()
        .map(|name| {
            FileItem::new(
                name.to_string(),
                std::path::PathBuf::from(format!("C:\\{name}")),
                FileType::File,
                0,
                None,
                0,
            )
        })
        .collect()
}

/// By default (`operate`) it lets the command through as before (#1484). This pins down the
/// **current behavior itself**.
#[test]
fn the_default_unmarked_action_lets_every_command_through() {
    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    for (id, _) in super::MARK_CONSUMING_COMMANDS {
        assert!(
            super::CommandHandler::passes_unmarked_gate(&mut setup.state, *id),
            "id={id} was stopped with the default setting"
        );
    }
    assert!(
        checked_rows(&setup).is_empty(),
        "a mark must not be set by default"
    );
}

/// `nothing`: with no marks, the operation command is not let through and **no mark is set
/// either** (#1484).
#[test]
fn nothing_blocks_the_command_without_marking() {
    let mut setup = setup_with_unmarked_action("nothing");
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    assert!(!super::CommandHandler::passes_unmarked_gate(
        &mut setup.state,
        menu::IDM_EDIT_DELETE
    ));
    assert!(checked_rows(&setup).is_empty(), "\"Do nothing\" set a mark");
}

/// `mark`: the 1st time marks the cursor row and no operation happens. **The 2nd time goes
/// through** (#1484).
///
/// "Press again and it runs" is the setting's description itself, so the test does not go green
/// by looking only at the 1st time.
#[test]
fn mark_checks_the_cursor_row_and_the_second_press_runs() {
    let mut setup = setup_with_unmarked_action("mark");
    seed_list_for_gate(&mut setup, two_files(), 1, &[]);

    assert!(
        !super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_COPY),
        "the 1st time does not start the operation"
    );
    assert_eq!(
        checked_rows(&setup),
        vec![1],
        "the cursor row is not marked"
    );

    assert!(
        super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_COPY),
        "the 2nd time, after the mark is set, goes through"
    );
    assert_eq!(
        checked_rows(&setup),
        vec![1],
        "the marks moved on the 2nd time"
    );
}

/// Even with `mark`, nothing happens when the cursor is on `..` (#1484 / #1274).
///
/// `..` is not a target of file operations, so even if it were marked the next move would stop at
/// the same place. **The check is made by kind** — leaving it to the real view would make the test
/// as lenient as the mock fails to reject.
#[test]
fn mark_never_checks_the_parent_dir_row() {
    let mut setup = setup_with_unmarked_action("mark");
    let items = vec![FileItem::new(
        "..".to_string(),
        std::path::PathBuf::from("C:\\"),
        FileType::ParentDir,
        0,
        None,
        0,
    )];
    seed_list_for_gate(&mut setup, items, 0, &[]);

    assert!(!super::CommandHandler::passes_unmarked_gate(
        &mut setup.state,
        menu::IDM_EDIT_DELETE
    ));
    assert!(checked_rows(&setup).is_empty(), "`..` was marked");
}

/// If there is even one check, the command is let through regardless of the setting (#1484).
#[test]
fn an_existing_mark_lets_the_command_through() {
    for action in ["mark", "nothing"] {
        let mut setup = setup_with_unmarked_action(action);
        seed_list_for_gate(&mut setup, two_files(), 0, &[1]);

        assert!(
            super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_DELETE),
            "{action}: stopped although marks were set"
        );
        assert_eq!(
            checked_rows(&setup),
            vec![1],
            "{action}: the marks increased"
        );
    }
}

/// The setting is resolved only after it is known that there is not a single check (#1917).
///
/// The ordinary route with marks — nearly all of copy, move and delete — passes through at
/// `has_any_checked()`, so there is no reason to pay for `ConfigStore::load()` (= a file read +
/// TOML parse) there.
///
/// **It is measured as a pair with the control (no marks).** "0 times" also holds for an
/// implementation that never calls `load`, so unless it is also checked that the count grows on
/// the stopping side, this check goes green as a no-op.
///
/// The counting hook is installed in `state.services.config_repository` because that is exactly
/// where `WindowState::confirmation_policy` reads from — the `AppConfig` passed to
/// `WindowState::new` is used only for the restore at startup and does not appear on this route.
#[test]
fn a_marked_command_never_reads_the_config() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingConfigStore {
        config: AppConfig,
        loads: Arc<AtomicUsize>,
    }

    impl crate::domain::config::ConfigStore for CountingConfigStore {
        fn load(&self) -> AppConfig {
            self.loads.fetch_add(1, Ordering::SeqCst);
            self.config.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// Installs a counting hook that returns `unmarked_action = "nothing"` and returns the number
    /// of `load` calls.
    fn count_loads(setup: &mut TestSetup) -> Arc<AtomicUsize> {
        let loads = Arc::new(AtomicUsize::new(0));
        let config = AppConfig {
            confirmations: Some(crate::domain::config::ConfirmationsConfig {
                unmarked_action: Some("nothing".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        setup.state.services.config_repository = Some(Arc::new(CountingConfigStore {
            config,
            loads: Arc::clone(&loads),
        }));
        loads
    }

    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[1]);
    let loads = count_loads(&mut setup);
    assert!(
        super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_DELETE),
        "stopped although marks were set"
    );
    assert_eq!(
        loads.load(Ordering::SeqCst),
        0,
        "the setting is read on the ordinary route with marks"
    );

    // Control: with no marks it stops, and **then** it reads the setting.
    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);
    let loads = count_loads(&mut setup);
    assert!(
        !super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_DELETE),
        "it went through although `nothing` is set and there are no marks"
    );
    assert!(
        loads.load(Ordering::SeqCst) >= 1,
        "it stopped without reading the setting — this check is not counting `load`"
    );
}

/// When the tree has the focus, **only commands whose target follows the focus pass through**
/// (#1484 / PR#1914 review finding).
///
/// The tree's target is the node itself and there is no concept of marks — without looking at
/// this, a delete pressed in the tree would silently die with "there are no marks". **On the other
/// hand, `ListOnly` must not be passed through**: duplicate, split and attribute change look up
/// `panes[active_idx]` directly, so even with the tree selected the target is the listing's mark
/// set. If passed through, the unmarked cursor row would be operated on as is.
///
/// **Every entry in the table is measured according to its classification** — a form that looks at
/// only one would let through the case where one of them moves to a different classification.
#[test]
fn a_tree_focus_bypasses_only_the_focus_following_commands() {
    use crate::presentation::command_handler::MarkTarget;
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = setup_with_unmarked_action("nothing");
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

    for (id, target) in super::MARK_CONSUMING_COMMANDS {
        let passed = super::CommandHandler::passes_unmarked_gate(&mut setup.state, *id);
        match target {
            // Outside an archive, the ones that are fixed to the listing only inside an archive are
            // treated the same as focus-following.
            MarkTarget::FollowsFocus | MarkTarget::ListOnlyInArchive => assert!(
                passed,
                "id={id} follows the focus but was stopped with the tree focused"
            ),
            MarkTarget::ListOnly => assert!(
                !passed,
                "id={id} has its target fixed to the listing but passed through with the tree \
                 focused (the unmarked cursor row is operated on as is)"
            ),
        }
    }
    assert!(checked_rows(&setup).is_empty(), "\"Do nothing\" set a mark");

    // Moving the current location into an archive turns `ListOnlyInArchive` to the
    // fixed-to-listing side (#1364). `handle_extract_paths` branches to `extract_from_open_archive`
    // here, and that one uses `pane_selection_entries`, i.e. it is fixed to the listing, so
    // passing it through would extract the cursor item inside the archive without marks (finding
    // of the 2nd round of PR#1914).
    open_an_archive_in_the_active_pane(&mut setup);
    for (id, target) in super::MARK_CONSUMING_COMMANDS {
        let passed = super::CommandHandler::passes_unmarked_gate(&mut setup.state, *id);
        match target {
            MarkTarget::FollowsFocus => {
                assert!(
                    passed,
                    "id={id} follows the focus but was stopped inside an archive"
                )
            }
            MarkTarget::ListOnly | MarkTarget::ListOnlyInArchive => assert!(
                !passed,
                "id={id} has its target fixed to the listing inside an archive but passed through"
            ),
        }
    }
    assert!(
        checked_rows(&setup).is_empty(),
        "\"Do nothing\" set a mark (inside an archive)"
    );
}

/// Moves the active pane's current location into an archive (`archive://`).
///
/// No real entity is needed — all the gatekeeper looks at is `VirtualPath::is_in_archive()`, the
/// same value `handle_extract_paths` uses for its branch. An empty `internal_path` means "the
/// archive root".
fn open_an_archive_in_the_active_pane(setup: &mut TestSetup) {
    let inside = VirtualPath::Archive {
        archive_path: Box::new(VirtualPath::Physical(std::path::PathBuf::from(
            "C:\\test_dir\\a.zip",
        ))),
        internal_path: std::path::PathBuf::new(),
    };
    let active = setup.state.ui.pane_manager.active_pane_index();
    setup.state.ui.pane_manager.panes[active]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(inside);
    assert!(
        setup.state.ui.pane_manager.panes[active]
            .get_current_path()
            .is_in_archive(),
        "it could not be moved into the archive"
    );
}

/// Both classifications exist (#1484).
///
/// `a_tree_focus_bypasses_only_the_focus_following_commands` scans the table, so it stays green
/// even if one of the classifications becomes empty — a **regression that folds the classification
/// into one** (a form that reverts the fix for the review finding) would become invisible.
#[test]
fn both_mark_target_kinds_are_represented() {
    use crate::presentation::command_handler::MarkTarget;

    for kind in [
        MarkTarget::FollowsFocus,
        MarkTarget::ListOnly,
        MarkTarget::ListOnlyInArchive,
    ] {
        assert!(
            super::MARK_CONSUMING_COMMANDS
                .iter()
                .any(|(_, t)| *t == kind),
            "there is not a single {kind:?} command"
        );
    }
}

/// A command not in the table is not stopped even without marks (#1484).
#[test]
fn a_command_outside_the_table_is_never_gated() {
    let mut setup = setup_with_unmarked_action("nothing");
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    for id in [
        menu::IDM_FILE_EXECUTE,
        menu::IDM_FILE_INFO,
        menu::IDM_EDIT_UNDO,
        menu::IDM_EDIT_UNDO_HISTORY,
    ] {
        assert!(
            super::CommandHandler::passes_unmarked_gate(&mut setup.state, id),
            "id={id} was caught by the gatekeeper"
        );
    }
}

/// The mark backup (#1394) decides "whether it consumes the listing's marks" with the same check as
/// the gatekeeper.
///
/// A focus-following command with the tree focused targets a tree node, so backing up would let an
/// operation that does not use marks wipe out the previous generation. Conversely, a command fixed
/// to the listing consumes the listing's marks even when the tree has the focus. An id not in the
/// table does not consume them.
#[test]
fn only_commands_consuming_the_list_marks_capture_them() {
    use crate::presentation::windows::window_state::FocusedPane;
    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    assert!(super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_EDIT_DELETE
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_INVERT
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_TO_END
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_TO_START
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_RANGE_FROM_LAST
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_SAME_EXTENSION
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_SAME_BASENAME
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_COPY_TO_OTHER
    ));
    assert!(!super::CommandHandler::consumes_list_marks(
        &setup.state,
        menu::IDM_MARK_COPY_FROM_OTHER
    ));

    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    assert!(
        !super::CommandHandler::consumes_list_marks(&setup.state, menu::IDM_EDIT_DELETE),
        "with the tree focused, the delete targets the tree node"
    );
    assert!(
        super::CommandHandler::consumes_list_marks(&setup.state, menu::IDM_FILE_DUPLICATE),
        "duplicate consumes the listing's marks regardless of the focus"
    );
}

// ─── Create Multiple Files (#2678) ─────────────────────────────────────────

/// Entry point: if it is not a local physical folder, it is refused without showing the dialog
/// (keys in `[keybindings]` do not go through the menu's dimming, so the entry point checks too).
#[test]
fn bulk_create_refuses_non_local_folders_without_opening_the_dialog() {
    let mut setup = TestSetup::new();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::Shell("shell:RecycleBinFolder".to_string()));
    let dialogs = setup.attach_dialog_service();
    setup.attach_job_manager();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_FILE_BULK_CREATE as u32)
    });

    assert!(dialogs.bulk_create_calls.lock().unwrap().is_empty());
    assert!(setup.state.ui.pending_create_files.is_empty());
}

/// Entry point → dialog → job: the listing's names (before filtering) are passed to the dialog as
/// existing, the confirmed names are created at the current location, and the history and the
/// result catcher are registered under the same job.
#[test]
fn bulk_create_passes_existing_names_and_creates_the_chosen_files() {
    use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};
    use crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice;
    use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

    let dir = tempfile::tempdir().expect("temp dir");
    let mut setup = TestSetup::new();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::from_physical(dir.path().to_path_buf()));
    attach_checked_items(&mut setup, vec![verify_file("Memo 01.txt", 1)], &[]);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .bulk_create_results
        .lock()
        .unwrap()
        .push_back(Some(BulkCreateChoice {
            template: ShellNewTemplate {
                extension: ".txt".to_string(),
                display_name: "Empty".to_string(),
                item_name: None,
                content: ShellNewContent::NullFile,
            },
            names: vec!["a1.txt".to_string(), "a2.txt".to_string()],
        }));
    let (notifier, _rx) = setup.attach_job_manager_capturing();

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_FILE_BULK_CREATE as u32)
    });

    let calls = dialogs.bulk_create_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "the dialog should open once");
    assert!(
        calls[0].existing.contains("MEMO 01.TXT"),
        "the listing's names should be passed as existing, case-insensitively"
    );
    assert!(
        calls[0].kinds[0].template.is_none(),
        "the first kind should be an empty file"
    );
    assert_eq!(setup.state.ui.pending_create_files.len(), 1);
    assert!(
        setup
            .state
            .ui
            .undo
            .pending
            .values()
            .any(|ctx| matches!(ctx, JobHistoryContext::ForwardCreateFiles(_))),
        "the history context should be registered"
    );

    notifier
        .wait_for_completion(crate::application::job_manager::file_op::CREATE_FILES_FROM_TEMPLATE);
    assert!(dir.path().join("a1.txt").is_file());
    assert!(dir.path().join("a2.txt").is_file());
}

// ---- Automatic sorting into folders with similar names (#1368) ----

fn sort_entry(dir: &str, name: &str, is_dir: bool) -> FileItem {
    FileItem::new(
        name.to_string(),
        std::path::PathBuf::from(format!(r"{dir}\{name}")),
        if is_dir {
            FileType::Directory
        } else {
            FileType::File
        },
        0,
        None,
        0,
    )
}

/// The standard listing for sorting (`C:\test_dir`): 2 folders and 2 files. The files (indexes 2,
/// 3) are selected.
fn attach_sort_listing(setup: &mut TestSetup) {
    use crate::presentation::windows::window_state::FocusedPane;
    attach_checked_items(
        setup,
        vec![
            sort_entry(r"C:\test_dir", "ABC商事", true),
            sort_entry(r"C:\test_dir", "ガイド", true),
            sort_entry(r"C:\test_dir", "見積_ABC商事.pdf", false),
            sort_entry(r"C:\test_dir", "ｶﾞｲﾄﾞ.txt", false),
        ],
        &[2, 3],
    );
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
}

fn run_sort_similar(setup: &mut TestSetup) {
    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_SORT_SIMILAR as u32)
    });
}

fn sort_choice(
    target: usize,
    is_move: bool,
    rows: Vec<(usize, usize)>,
) -> crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice {
    crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice {
        target,
        is_move,
        rows,
    }
}

/// The confirmed rows are submitted as one transfer, and each item has `rel_dir = [sort target]`.
///
/// Fails when: the transfer splits into 2 or more (the Undo would be needed N times), `rel_dir` is
/// empty (the items do not go into the sort target and are carried directly under the
/// destination), or the move flag or the destination is off.
#[test]
fn sort_similar_submits_one_transfer_with_rel_dirs() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .similar_sort_results
        .lock()
        .unwrap()
        .push_back(Some(sort_choice(0, true, vec![(0, 0), (1, 1)])));
    let (_notifier, _rx) = setup.attach_job_manager_capturing();

    run_sort_similar(&mut setup);

    assert_eq!(dialogs.similar_sort_calls.lock().unwrap().len(), 1);
    let reports: Vec<_> = setup.state.ui.pending_transfer_report.values().collect();
    assert_eq!(reports.len(), 1, "the sorting should be one transfer");
    let report = reports[0];
    assert!(report.is_move);
    let rel_dirs: Vec<Vec<String>> = report.sources.iter().map(|s| s.rel_dir.clone()).collect();
    assert_eq!(
        rel_dirs,
        vec![vec!["ABC商事".to_string()], vec!["ガイド".to_string()]]
    );
    assert_eq!(
        report.dest,
        *setup.state.ui.pane_manager.panes[0].get_current_path()
    );
}

/// Rows unchecked in the preview (rows that do not appear in the confirmed value) are not carried.
///
/// Fails when: all the items of the selection are carried (the rows are ignored).
#[test]
fn sort_similar_unchecked_rows_are_not_transferred() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    dialogs
        .similar_sort_results
        .lock()
        .unwrap()
        .push_back(Some(sort_choice(0, false, vec![(1, 1)])));
    let (_notifier, _rx) = setup.attach_job_manager_capturing();

    run_sort_similar(&mut setup);

    let reports: Vec<_> = setup.state.ui.pending_transfer_report.values().collect();
    assert_eq!(reports.len(), 1);
    assert!(!reports[0].is_move);
    assert_eq!(reports[0].sources.len(), 1);
    assert_eq!(reports[0].sources[0].rel_dir, vec!["ガイド".to_string()]);
}

/// If the dialog is canceled, nothing is submitted.
#[test]
fn sort_similar_cancel_submits_nothing() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    dialogs.similar_sort_results.lock().unwrap().push_back(None);
    let (_notifier, _rx) = setup.attach_job_manager_capturing();

    run_sort_similar(&mut setup);

    assert_eq!(dialogs.similar_sort_calls.lock().unwrap().len(), 1);
    assert!(setup.state.ui.pending_transfer_report.is_empty());
}

/// In a synthetic view such as search results, it is refused before the dialog is opened (a row
/// does not represent "directly under that place").
///
/// Fails when: the dialog is opened in a synthetic view.
#[test]
fn sort_similar_refuses_synthetic_view() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    // Control: in a real folder the dialog opens.
    run_sort_similar(&mut setup);
    assert_eq!(dialogs.similar_sort_calls.lock().unwrap().len(), 1);
    dialogs.similar_sort_calls.lock().unwrap().clear();

    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::from_string("search://C:/test_dir?q=a"));
    run_sort_similar(&mut setup);

    assert!(dialogs.similar_sort_calls.lock().unwrap().is_empty());
}

/// When the tree has the focus, it is refused before the dialog is opened.
///
/// Fails when: it tries to sort the listing's selection even when started from the tree.
#[test]
fn sort_similar_refuses_tree_focus() {
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

    run_sort_similar(&mut setup);

    assert!(dialogs.similar_sort_calls.lock().unwrap().is_empty());
}

/// When the source FS is not writable, a move cannot be chosen (`move_allowed` is false). On a
/// writable FS it is true.
///
/// Fails when: a move is allowed even for a read-only source (submitting a move that cannot delete
/// from the source).
#[test]
fn sort_similar_move_not_offered_for_readonly_source() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.similar_sort_results.lock().unwrap().push_back(None);
    run_sort_similar(&mut setup);
    assert!(
        dialogs.similar_sort_calls.lock().unwrap()[0].move_allowed,
        "control: a move can be chosen for a writable source"
    );
    dialogs.similar_sort_calls.lock().unwrap().clear();

    let readonly: Arc<dyn crate::domain::FileSystem> =
        Arc::new(crate::tests::mocks::MockReadOnlyFs(
            crate::tests::mocks::MockFileSystem::new(vec!["C:\\test_dir"]),
        ));
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_fs_for_test(readonly);
    dialogs.similar_sort_results.lock().unwrap().push_back(None);
    run_sort_similar(&mut setup);

    let calls = dialogs.similar_sort_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].move_allowed);
}

/// The selected folder itself is removed from the candidates in the same place (it cannot be
/// carried into itself).
///
/// Fails when: `excluded` stays empty and the selected folder remains among the sort target
/// candidates.
#[test]
fn sort_similar_request_excludes_selected_folder() {
    let mut setup = TestSetup::new();
    // Select `ABC商事` (a folder, index 0) and `ガイド資料.txt` (the only destination for the file
    // is `ガイド`).
    attach_checked_items(
        &mut setup,
        vec![
            sort_entry(r"C:\test_dir", "ABC商事", true),
            sort_entry(r"C:\test_dir", "ガイド", true),
            sort_entry(r"C:\test_dir", "ガイド資料.txt", false),
        ],
        &[0, 2],
    );
    setup.state.ui.layout_state.last_focused_pane =
        crate::presentation::windows::window_state::FocusedPane::ListView;
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.similar_sort_results.lock().unwrap().push_back(None);

    run_sort_similar(&mut setup);

    let calls = dialogs.similar_sort_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].targets[0].folders[0], "ABC商事");
    assert_eq!(calls[0].targets[0].excluded, vec![0]);
}

/// If the opposite pane also has folders, there are 2 scan targets, and choosing that one makes the
/// destination the opposite pane's current folder.
///
/// Fails when: the opposite side is not among the scan targets, or the destination stays this
/// folder even after choosing it.
#[test]
fn sort_similar_opposite_target_uses_opposite_dest() {
    use crate::presentation::windows::window_state::FocusedPane;

    let mut setup = TestSetup::new();
    setup.make_dual_panes(r"C:\other_dir");
    let dialogs = setup.attach_dialog_service();
    let views: [(Vec<FileItem>, Vec<i32>); 2] = [
        (
            vec![
                sort_entry(r"C:\test_dir", "ABC商事", true),
                sort_entry(r"C:\test_dir", "ガイド資料.txt", false),
            ],
            vec![1],
        ),
        (
            vec![sort_entry(r"C:\other_dir", "ガイド", true)],
            Vec::new(),
        ),
    ];
    for (index, (items, checked)) in views.into_iter().enumerate() {
        let view = crate::tests::mocks::MockListView::new();
        view.set_model(Box::new(FileItemModel::new(items)));
        *view.checked_indices.lock().unwrap() = checked;
        setup.state.ui.pane_manager.panes[index]
            .active_tab_mut()
            .list_view = Some(Box::new(view));
    }
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    setup.state.ui.pane_manager.set_active_pane_index(0);
    dialogs
        .similar_sort_results
        .lock()
        .unwrap()
        .push_back(Some(sort_choice(1, false, vec![(0, 0)])));

    run_sort_similar(&mut setup);

    let calls = dialogs.similar_sort_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].targets.len(),
        2,
        "2 targets: this folder and the opposite side"
    );
    let reports: Vec<_> = setup.state.ui.pending_transfer_report.values().collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].dest,
        *setup.state.ui.pane_manager.panes[1].get_current_path()
    );
    assert_eq!(reports[0].sources[0].rel_dir, vec!["ガイド".to_string()]);
}

/// Installs a tree with one expanded folder and an address bar that serves as the entry point for
/// filtering (#2742).
///
/// The node is made the active pane's current location (`C:\test_dir`) itself, and the selection
/// is left empty. Otherwise `tree-reveal-current` cannot find a target to realign to, and even if
/// it acts on the hidden tree it cannot be observed (the check would pass even with the
/// gatekeeper removed).
fn setup_with_expanded_tree() -> TestSetup {
    use crate::tests::mocks::{MockAddressBar, MockTreeView};

    let mut setup = TestSetup::new();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();
    let VirtualPath::Physical(current_path) = current.clone() else {
        panic!("precondition: the current location is a physical path: {current:?}");
    };
    let root = FileItem::new(
        "test_dir".to_string(),
        current_path,
        FileType::Directory,
        0,
        None,
        0,
    );
    let tv = MockTreeView::new(vec![root]);
    tv.model.borrow_mut().set_node_expanded(0, true);
    assert!(
        tv.model.borrow().is_node_expanded(0),
        "precondition: expanded"
    );
    setup.state.ui.tree_view_state.view = Some(Box::new(tv));
    setup.state.ui.tree_view_state.item_map.insert(0, current);
    setup.state.ui.ui_components.address_bar = Some(Box::new(MockAddressBar::new()));
    setup
}

fn tree_root_expanded(setup: &TestSetup) -> bool {
    setup
        .state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .expect("the tree is installed")
        .is_node_expanded(0)
}

/// Runs it from the `WM_COMMAND` merge point (key bindings, `steps`, the menu and the palette all
/// go through it).
fn dispatch(setup: &mut TestSetup, id: usize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    // SAFETY: a synchronous call on a test state that has no real window. No pointer is passed.
    unsafe {
        super::CommandHandler::handle(
            HWND(std::ptr::null_mut()),
            &mut setup.state,
            WPARAM(id),
            LPARAM(0),
        );
    }
}

/// While the tree is hidden, running a tree command from the merge point does nothing (#2742).
///
/// **Fails when**: the gatekeeper (`passes_tree_visibility_gate`) is missing — `enabled:
/// is_tree_visible` has no effect on a run from a key binding (it only affects the display in the
/// menu and palette and the check just before a `steps` run), so a run that arrived via a key
/// binding folds the hidden tree (saved in `expanded_tree_nodes` and kept until the next
/// startup) and lets keystrokes be absorbed into an invisible filter. Only `toggle-tree-lock` has
/// the same check at the entry of `TreeController::toggle_lock` as well, so this check does not
/// fail even if the gatekeeper is removed (a double safeguard).
#[test]
fn tree_commands_do_nothing_while_the_tree_is_hidden() {
    let mut failures = Vec::new();
    for (id, name) in [
        (menu::IDM_TREE_COLLAPSE_ALL, "tree-collapse-all"),
        (menu::IDM_TREE_COLLAPSE_OTHERS, "tree-collapse-others"),
        (menu::IDM_TREE_REVEAL_CURRENT, "tree-reveal-current"),
        (menu::IDM_TREE_FILTER, "tree-filter"),
        (menu::IDM_TREE_LOCK, "toggle-tree-lock"),
    ] {
        let mut setup = setup_with_expanded_tree();
        setup.state.ui.layout_state.show_tree_view = false;
        let mode_before = setup.state.ui.ui_components.omnibar_mode;
        let selected_before = setup
            .state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.selected_node());

        dispatch(&mut setup, id);

        if !tree_root_expanded(&setup) {
            failures.push(format!("{name}: folded the hidden tree"));
        }
        if setup.state.ui.ui_components.omnibar_mode != mode_before {
            failures.push(format!("{name}: entered the filter of the invisible tree"));
        }
        let selected_after = setup
            .state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.selected_node());
        if selected_after != selected_before {
            failures.push(format!("{name}: moved the selection of the hidden tree"));
        }
        if setup.state.ui.tree_view_state.locked {
            failures.push(format!("{name}: set the lock on the hidden tree"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Control: if the tree is shown, running from the same merge point takes effect (#2742).
///
/// **Fails when**: the gatekeeper blocks too much (it rejects even a shown tree / it rejects even
/// ids not in the table).
#[test]
fn tree_commands_act_while_the_tree_is_visible() {
    use crate::presentation::components::omnibar::OmnibarMode;

    let mut setup = setup_with_expanded_tree();
    setup.state.ui.layout_state.show_tree_view = true;
    dispatch(&mut setup, menu::IDM_TREE_COLLAPSE_ALL);
    assert!(!tree_root_expanded(&setup), "a shown tree is folded");

    let mut setup = setup_with_expanded_tree();
    setup.state.ui.layout_state.show_tree_view = true;
    dispatch(&mut setup, menu::IDM_TREE_FILTER);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::TreeFilter,
        "with a shown tree it enters the filter"
    );
}

/// The gatekeeper's table (`TREE_VISIBLE_COMMANDS`) matches the set of commands that are "enabled
/// only while the tree is shown" in the registry (#2742).
///
/// The set is derived from the registry: the commands whose `enabled` changes from false to true
/// when only `tree_visible` is set in the default context.
///
/// **Fails when**: a tree command with `enabled: is_tree_visible` is added and forgotten in the
/// table (the hole through which a key binding acts on a hidden tree opens again) / an id that
/// remains in the table changes to a different condition on the registry side.
#[test]
fn tree_visible_gate_matches_the_registry() {
    use crate::presentation::command_registry::{COMMANDS, CommandContext};
    use std::collections::BTreeSet;

    let hidden = CommandContext::default();
    let shown = CommandContext {
        tree_visible: true,
        ..CommandContext::default()
    };
    let from_registry: BTreeSet<usize> = COMMANDS
        .iter()
        .filter(|c| !(c.enabled)(&hidden) && (c.enabled)(&shown))
        .map(|c| c.id)
        .collect();
    let gated: BTreeSet<usize> = super::TREE_VISIBLE_COMMANDS.iter().copied().collect();
    assert_eq!(from_registry, gated);
}

/// The folder bar (#1431) toggle flips `show_folder_bar` and the band height follows. The default
/// is OFF. The toolbar and status bar do not move.
#[test]
fn toggle_folder_bar_flips_and_relayouts() {
    use crate::presentation::constants::layout;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let dpi = setup.state.ui.theme_state.theme.dpi;
    let id = menu::IDM_VIEW_FOLDER_BAR as u32;

    assert!(
        !setup.state.ui.layout_state.show_folder_bar,
        "hidden by default"
    );
    let hidden = setup.state.header_band_height();
    assert_eq!(hidden, layout::header_band_height(dpi, true, false));

    assert!(ViewHandler::handle(window, &mut setup.state, id).is_some());
    assert!(
        setup.state.ui.layout_state.show_folder_bar,
        "shown by one press"
    );
    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, true, true),
        "when shown, the band grows by the folder bar row"
    );
    assert!(setup.state.header_band_height() > hidden);
    assert!(
        setup.state.ui.layout_state.show_toolbar,
        "the toolbar does not move"
    );
    assert!(
        setup.state.ui.layout_state.show_status_bar,
        "the status bar does not move"
    );

    // Save it to the config on the spot. Without saving, merely pressing OK in the settings dialog
    // (which sets its checks from the on-disk values and writes them back on OK) for another
    // purpose would make the bar disappear (self-review of #1431).
    let saved = |s: &TestSetup| {
        s.state
            .services
            .config_repository
            .as_ref()
            .unwrap()
            .load()
            .window
            .show_folder_bar
    };
    assert!(saved(&setup), "the shown state is saved");

    assert!(ViewHandler::handle(window, &mut setup.state, id).is_some());
    assert!(
        !setup.state.ui.layout_state.show_folder_bar,
        "restored by another press"
    );
    assert_eq!(setup.state.header_band_height(), hidden);
    assert!(!saved(&setup), "the hidden state is saved too");
}
