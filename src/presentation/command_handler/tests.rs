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
    /// ペインの現在 FS でもある `MockFileSystem`。読み出す中身を仕込む用（#643）。
    fs: Arc<MockFileSystem>,
    _config_file: crate::tests::temp_files::TempConfig,
}

impl TestSetup {
    fn new() -> Self {
        Self::with_config(AppConfig::default())
    }

    /// config を差し替えて組む（#1420）。`WindowState::new` は起動時の**復元**そのものなので、
    /// 「config の値が UI 状態へ載るか」はこの入口を通さないと確かめられない。
    fn with_config(config: AppConfig) -> Self {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\test_dir",
            // `C:\test_dir` と親子にならない別フォルダー。同期（#940）は入れ子の組み合わせを
            // 入口で拒否するため、重なりを伴わない 2 ペイン構成を作るのに要る。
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
        // `WindowState::new` は本物の `WindowsDialogService` を据える。ナビゲーション失敗時の
        // `show_navigation_error` が MessageBox を開くとテストが復帰しなくなるため、モックへ差し替える。
        setup.state.services.dialog_service = Arc::new(MockDialogService::new());
        setup
    }

    /// DriveBar 入りの `MockToolbar` を差し込む（#977）。`drives` を項目に積み、`selected` を
    /// 選択状態にする。toolbar が無いと `ControlEventHandler` は DriveBar 分岐の本体へ入らない。
    ///
    /// 項目文字列は本番 `FileSystem::list_drives()` と同じ `"C:\"` 形式で渡す。
    fn attach_drive_bar(&mut self, drives: &[&str], selected: usize) {
        let toolbar = MockToolbar::new();
        for drive in drives {
            toolbar.drive_bar.add_drive(drive);
        }
        toolbar.drive_bar.set_cur_sel(selected);
        self.state.ui.ui_components.toolbar = Some(Box::new(toolbar));
    }

    /// 2 ペイン表示にし、逆ペイン（index 1）を `other_path` へ寄せる（#869）。
    ///
    /// `view_factory` を差し替えるのは、既定の `WindowsViewFactory` が null 親ウィンドウでは
    /// 子ウィンドウを生成できないため。逆ペインを別パスへ動かすのは同期テストの前提で、
    /// `set_dual_mode` は新ペインをアクティブペインと同じパスで作る（そのままでは
    /// 「同期した」と「元から同じ」を区別できない）。`attach_job_manager` より先に呼ぶこと
    /// （ここでの refresh がテスト対象の列挙要求に混ざらないようにする）。
    fn make_dual_panes(&mut self, other_path: &str) {
        use crate::presentation::windows::window_state::{
            NavigationController, PaneLifecycleController,
        };
        self.state.services.view_factory = Arc::new(crate::tests::mocks::MockViewFactory);
        PaneLifecycleController::set_dual_mode(&mut self.state, true, HWND(std::ptr::null_mut()));
        assert_eq!(self.state.ui.pane_manager.panes.len(), 2);
        NavigationController::set_path(&mut self.state, 1, VirtualPath::from_string(other_path))
            .expect("逆ペインを別パスへ寄せられるべき");
        assert_ne!(
            self.state.ui.pane_manager.panes[0].get_current_path(),
            self.state.ui.pane_manager.panes[1].get_current_path(),
            "同期テストの前提として 2 ペインは別パスを開いているべき"
        );
    }

    /// 観測可能な `MockDialogService` へ差し替え、そのハンドルを返す（#861）。
    ///
    /// `TestSetup::new` が据えるモックは握られていないため、戻り値を積んだり引数を検証したり
    /// できない。ダイアログの戻り値でコマンドの挙動が変わる経路はこれで差し替える。
    fn attach_dialog_service(&mut self) -> Arc<MockDialogService> {
        let service = Arc::new(MockDialogService::new());
        self.state.services.dialog_service = service.clone();
        service
    }

    /// 両ペインへ `MockListView` を据え、それぞれの一覧を流し込む（#861）。
    ///
    /// `WindowState::new` の時点では本物の `ViewFactory` が null 親ウィンドウで ListView を
    /// 生成できないため、比較対象の一覧を持つビューはテスト側で明示的に用意する。
    fn attach_list_views(&mut self, active: Vec<FileItem>, other: Vec<FileItem>) {
        self.attach_list_views_filtered(active, other, None);
    }

    /// [`attach_list_views`](Self::attach_list_views) に加え、逆ペインへ即時フィルター（#642）を
    /// 適用する。フォルダー比較の相手側が絞り込まれていても実在項目で比較されることの検証用。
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

    /// 全ペインへ観測可能な `MockListView` を据え、各ペインの `calls`（#1404 の `focus_pane`
    /// 検証用）を返す。既存の一覧（`make_dual_panes` が `MockViewFactory` 経由で据えたものを
    /// 含む）は上書きする——差し替え前のものは `calls` を外から覗けないため。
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

    /// 列挙ジョブを実行する `JobManager` を据え、投入パスの受信口を返す（#977）。
    ///
    /// `WindowState::new` は `job_manager: None` で始まるため、これが無いと
    /// `request_navigation` がジョブ投入前に return してしまい経路を観測できない。
    fn attach_job_manager(&mut self) -> mpsc::Receiver<VirtualPath> {
        self.attach_job_manager_capturing().1
    }

    /// [`attach_job_manager`](Self::attach_job_manager) と同じものを据えつつ、完了通知の
    /// 記録先も返す（#643）。ジョブが実際に走ったことを固定 sleep ではなく
    /// `wait_for_completion` で待つのに要る（#1076 / #1143）。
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

    /// 列挙要求を**どのペインへ投入したか込み**で観測する（#1393）。
    ///
    /// [`attach_job_manager`](Self::attach_job_manager) はパスしか流さないため、2 ペインが
    /// 同時に動くコマンド（交換）では「どちらのペインがどちらのパスへ行ったか」を固定できない。
    /// 完了通知は並行するジョブ間で到着順が決まらないので、`pane_index` を鍵にして突き合わせる。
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

/// ツリーを隠すとツリー選択のロックが外れる（#1898）。
///
/// **落ちる条件**: 非表示の経路がロックを残す（見えないツリーの「ツリー ロック中」が
/// ステータスバーに残り、再表示したツリーが現在地へ追随しない）。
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
        "ツリーを隠したらロックも外れるべき"
    );
}

/// ツールバー / ステータスバーの表示トグル（#1505）。
///
/// 既定は両方 ON（`WindowConfig::default`）。1 回で消え、もう 1 回で戻ることと、**片方を
/// 触っても他方が動かない**ことを見る（コピペで作った 2 本目が同じフィールドを反転している、
/// を落とす）。
#[test]
fn the_bars_toggle_independently() {
    /// 状態を 1 つ読み出す述語。表を 1 行 1 ケースに保つための短縮名。
    type Read = fn(&WindowState) -> bool;

    // (コマンド id, 動くはずのフィールド, 動いてはいけないフィールド)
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
        assert!(target(&setup.state), "id {id}: 既定は表示");

        assert!(ViewHandler::handle(window, &mut setup.state, id as u32).is_some());
        assert!(!target(&setup.state), "id {id}: 1 回で消える");
        assert!(other(&setup.state), "id {id}: もう一方は動かない");

        assert!(ViewHandler::handle(window, &mut setup.state, id as u32).is_some());
        assert!(target(&setup.state), "id {id}: もう 1 回で戻る");
        assert!(other(&setup.state), "id {id}: もう一方は動かない");
    }
}

/// ヘッダー帯の高さがツールバーの表示状態へ追随する（#1505）。
///
/// `WindowState::header_band_height` は帯を読む 4 か所（レイアウト・親 `WM_PAINT` の帯クリア・
/// Mica の延長量・`apply_header_backdrop`）が共有する唯一の入口。ここが `show_toolbar` を
/// 渡し忘れて `true` 決め打ちになっても、`constants` 側の単体テストは緑のまま通る。
#[test]
fn the_header_band_shrinks_when_the_toolbar_is_hidden() {
    use crate::presentation::constants::layout;

    let mut setup = TestSetup::new();
    let dpi = setup.state.ui.theme_state.theme.dpi;

    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, true, false),
        "既定（表示）はコマンドバー行を含む高さ"
    );

    setup.state.ui.layout_state.show_toolbar = false;
    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, false, false),
        "非表示にしたらコマンドバー行のぶん縮む"
    );
    assert!(
        setup.state.header_band_height() < layout::header_band_height(dpi, true, false),
        "実際に小さくなっていること（両者が同値だと上の 2 つは無意味に緑になる）"
    );
}

/// ステータスバー帯とトーストの下端余白が同じ表示状態を見る（#1505）。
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

/// 起動時にツリー幅を config から復元する（#1420）。
///
/// `WindowState::new` を通す形にしているのは、以前ここが `tree_splitter_pos: 0.25` の
/// べた書きだったから。クランプ関数の単体テストだけでは「また固定値を入れる」変異を拾えない。
#[test]
fn the_tree_width_is_restored_from_the_config() {
    let mut config = AppConfig::default();
    config.window.tree_splitter_pos = Some(0.42);
    config.window.splitter_pos = Some(0.37);

    let setup = TestSetup::with_config(config);

    assert_eq!(setup.state.ui.layout_state.tree_splitter_pos, 0.42);
    assert_eq!(setup.state.ui.layout_state.pane_splitter_pos, 0.37);
}

/// 未設定なら既定（`LayoutState::default()`）で立ち上がる（#1420）。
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

/// 手で書いた範囲外の値は、ドラッグと同じ範囲へ丸めてから載せる（#1420）。
///
/// config.toml は利用者が直接編集できるため、`5.0` のような値がそのまま効くと
/// ツリーが幅いっぱいを占めて一覧が消え、splitter も掴めなくなる。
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

/// 「新しいウィンドウ」（#798）は建てるのではなく `AppMessage::OpenWindow` を投函して
/// 終わる。投函先の HWND が null のテストではここで完結する——`&mut WindowState` を握った
/// まま `CreateWindowExW` を呼ぶ形（新しい窓の `WM_CREATE` がこの窓へ同期でメッセージを
/// 届ける）に戻ると、ここは通っても `tests/modal_dialog_borrow_test.rs` の族の穴が開く。
#[test]
fn new_window_is_dispatched_to_its_handler() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_NEW_WINDOW as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    // 投函で終わるので、この窓のペイン構成は変わらない。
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

/// DriveBar の選択（`CBN_SELCHANGE`）が、選択中ドライブのルートへのナビゲーションとして
/// アクティブペインに届くこと。`get_selected_drive()` → `VirtualPath::from_string` →
/// `navigate_to_path` の結線を、投入された列挙要求のパスで観測する。
///
/// カレント（`C:\`）とは**別のドライブ**を選ぶことで、「選択値が流れた」ことと「単に
/// カレントを再列挙しただけ」を区別する。
///
/// #977: 以前は `TestSetup` が toolbar を持たず `control.rs` の分岐が最初の
/// `let Some(tb)` で短絡していたため、無条件 `return Some(LRESULT(0))` の戻り値だけを
/// 見て常に緑になっていた。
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
        "DriveBar 宛の通知はここで消費されるべき"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index();
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "アクティブタブに列挙ジョブが載るべき"
    );

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("選択したドライブの列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("D:\\"),
        "選択中ドライブのルートへナビゲートすべき"
    );
}

/// DriveBar 宛でも `CBN_SELCHANGE` 以外の通知ではナビゲートせず、通知だけを飲み込むこと。
/// `control.rs` の `code` 判定を固定する（フォーカス移動のたびに再列挙しない）。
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
        "DriveBar 宛の通知はここで消費されるべき"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index();
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "CBN_SELCHANGE 以外では列挙ジョブを投入しないべき"
    );
}

/// `Ctrl+←` / `Ctrl+→`（#1491）の 2 コマンドが、アクティブペインを前後のドライブルートへ
/// ナビゲートさせること。`WM_COMMAND` の id から `list_drives()` → 巡回 → `navigate_to_path`
/// までの結線を、投入された列挙要求のパスで観測する（#977 の型）。
///
/// 一覧を 3 台にして「次」と「前」で**別のドライブ**へ行くことを見る。2 台だと前後が同じ
/// ドライブになり、方向を取り違える変異（`forward` の無視）が緑のまま通る。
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
        .expect("アクティブペインを C: 配下へ寄せられるべき");
        let requested_paths = setup.attach_job_manager();
        let window = HWND(std::ptr::null_mut());

        let res = NavigationHandler::handle(window, &mut setup.state, id as u32);
        assert_eq!(res, Some(LRESULT(0)), "id={id} はここで消費されるべき");

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("巡回先の列挙要求が投入されるべき");
        assert_eq!(
            requested,
            VirtualPath::from_string(expected),
            "id={id} の行き先が違う"
        );
    }
}

/// 現在地からドライブを決められないとき、巡回の基点は**ドライブバーが選択しているドライブ**に
/// なること（PR#1639 のレビュー指摘）。
///
/// `select_drive_from_path` は非ディスクのパスで選択を変えないので、`E:` を見た後にクラウドへ
/// 移ってもハイライトは `E:` のまま。ここで `C:` へ落とすと画面と食い違う。
///
/// 一覧に**無い**ドライブ（`C:`）へペインを置くことで、`MockFileSystem` が列挙できない疑似
/// パスを使わずに同じ分岐へ入れている。`C:` は一覧に無いので `C:` フォールバックも空振りし、
/// バーの選択を見ないと先頭（`D:`）の次＝`E:` になる。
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
    .expect("アクティブペインを一覧に無いドライブへ寄せられるべき");
    setup.attach_drive_bar(&["D:\\", "E:\\", "F:\\"], 1); // ハイライトは E:
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_NEXT_DRIVE as u32);
    assert_eq!(res, Some(LRESULT(0)));

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("巡回先の列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("F:\\"),
        "ハイライト中の E: の次へ行くべき（バーを見ないと D: の次の E: になる）"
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

/// マークモード中に COMBOBOX の選択通知が来ても、履歴ナビゲートを起こさないこと（#1487）。
///
/// マークモードでは `F4` / `↑` / `↓` が握り潰される（`FilterInputKeyHandler`）ので普段は
/// 開かないが、ドロップダウンのボタンはマウスで押せて**帯には履歴が載ったまま**である。
///
/// 履歴ナビゲートの側は「編集モードとパンくずモードのときだけ」という**許す姿**で書いてある。
/// 除外を `!filter_mode && !command_mode && …` と並べる形だと、モードを足したときに書き足し
/// 忘れた新モードのドロップダウンが「選んだらどこかへ移動する」帯になる。
#[test]
fn mark_mode_swallows_the_dropdown_selection_instead_of_navigating() {
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::tests::mocks::MockAddressBar;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let address_bar = MockAddressBar::new();
    setup.state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
    // 抑止が外れたときに実際に動く先を用意しておく（無いと「移動しない」を測れない）。
    address_bar.select_history(r"C:\other_dir");

    OmnibarController::activate_mark(&mut setup.state, window);
    assert_eq!(setup.state.ui.ui_components.omnibar_mode, OmnibarMode::Mark);

    ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::ADDRESS_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );

    // 見るのは**戻り値ではなく起きなかったこと**。門番は「移動を起こす枝へ入らない」形で
    // 書いてあり、通知そのものはフィルター / 検索モードと同じく素通しする。
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "履歴の選択でナビゲートしてはいけない"
    );
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Mark,
        "モードも変えない"
    );

    // 対照: 編集モードなら同じ通知で実際に移動する（＝上の assert が空振りしていない）。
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
        "編集モードでは履歴の選択で移動する"
    );
}

/// `O`（[`menu::IDM_PANE_SYNC_TO_OTHER`]）で逆ペインがアクティブペインのパスへナビゲートし、
/// アクティブペイン自身は動かないこと（#869）。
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
        .expect("逆ペインへの列挙要求が投入されるべき");
    assert_eq!(
        requested, active_path,
        "逆ペインはアクティブペインと同じパスへナビゲートすべき"
    );
    assert!(
        setup.state.ui.pane_manager.panes[1]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "逆ペインのアクティブタブに列挙ジョブが載るべき"
    );
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "同期元のアクティブペインは動かないべき"
    );
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "同期でアクティブペインは移らないべき"
    );
}

/// `Ctrl+O`（#2585 で `Shift+O` から移した。[`menu::IDM_PANE_SYNC_FROM_OTHER`]）は逆方向で、アクティブペインが逆ペインの
/// パスへナビゲートすること（#869）。`O` と取り違えていないことを固定する。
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
        .expect("アクティブペインへの列挙要求が投入されるべき");
    assert_eq!(
        requested, other_path,
        "アクティブペインは逆ペインと同じパスへナビゲートすべき"
    );
    assert!(
        setup.state.ui.pane_manager.panes[1]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "同期元の逆ペインは動かないべき"
    );
}

/// 既に同じパスを開いている 2 ペインでは、同期しても列挙を投入しないこと（#869）。
/// 同一パスの履歴を積まないための短絡を固定する。
#[test]
fn pane_sync_does_nothing_when_both_panes_are_already_on_the_same_path() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    // アクティブペインを逆ペインと同じパスへ寄せる（初期パス `C:\` は `MockFileSystem` に
    // 実体が無く列挙できないため、両ペインを実体のある `C:\test_dir` で揃える）。
    let other_path = setup.state.ui.pane_manager.panes[1]
        .get_current_path()
        .clone();
    crate::presentation::windows::window_state::NavigationController::set_path(
        &mut setup.state,
        0,
        other_path,
    )
    .expect("アクティブペインを逆ペインと同じパスへ寄せられるべき");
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
        "同一パスなら列挙を投入しないべき"
    );
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "同一パスなら列挙要求は飛ばないべき"
    );
}

/// [`menu::IDM_PANE_SWAP`] で 2 ペインが**互いのパスへ**ナビゲートすること（#1393）。
///
/// 「合わせる」（#869）との違いはここだけなので、片側だけ動く / 両方が同じパスへ揃う実装を
/// 落とせるよう、どのペインがどのパスへ行ったかを `pane_index` で突き合わせる。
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
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");

    // 2 本の列挙ジョブは並行して走るため到着順は決まらない。ペイン番号を鍵にして集める。
    let mut requested_by_pane = std::collections::HashMap::new();
    for _ in 0..2 {
        let (pane_index, path) = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("両ペインへ列挙要求が投入されるべき");
        assert!(
            requested_by_pane.insert(pane_index, path).is_none(),
            "同じペインへ 2 回投入されている（もう一方が動いていない）"
        );
    }
    assert_eq!(
        requested_by_pane.get(&0),
        Some(&other_path),
        "アクティブペインは逆ペインのパスへ移るべき"
    );
    assert_eq!(
        requested_by_pane.get(&1),
        Some(&active_path),
        "逆ペインはアクティブペインのパスへ移るべき"
    );
    for index in [0, 1] {
        assert!(
            setup.state.ui.pane_manager.panes[index]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "ペイン {index} のアクティブタブに列挙ジョブが載るべき"
        );
    }
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "交換でアクティブペインは移らないべき"
    );
}

/// 既に同じパスを開いている 2 ペインでは、交換しても列挙を投入しないこと（#1393）。
/// 見た目が変わらないのに両ペインの履歴だけが伸びるのを防ぐ短絡を固定する。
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
    .expect("アクティブペインを逆ペインと同じパスへ寄せられるべき");
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_SWAP as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "同一パスなら列挙要求は飛ばないべき"
    );
}

/// [`menu::IDM_PANE_FOCUS_OTHER`] で対ペインがアクティブ化され、コンテンツビューへ
/// `set_focus` が届くこと（#1404）。往復するので、戻ったときにも元のペインへ届くことまで見る。
#[test]
fn focus_other_pane_activates_and_focuses_the_other_pane() {
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    let calls = setup.attach_focus_probes();
    let window = HWND(std::ptr::null_mut());

    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 0);

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert!(
        calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
        "ペイン 1 の一覧へ set_focus が届いていない"
    );
    assert!(
        !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "ペイン 0 の一覧へ set_focus が届いてはいけない"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        setup.state.ui.pane_manager.active_pane_index(),
        0,
        "もう一度実行すると元のペインへ戻るべき（往復）"
    );
    assert!(
        calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "戻ったペイン 0 の一覧へ set_focus が届いていない"
    );
}

/// 単一ペイン表示では [`menu::IDM_PANE_FOCUS_OTHER`] は警告トーストで何もしない（#1404）。
/// `sync-to-other` / `swap-panes` と同じ既定（迷ったら有効にするのでなく、単一ペインで
/// レイアウトが変わってはいけない側）。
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
        "単一ペインではアクティブペインは動かないべき"
    );
    assert!(
        !calls[0].lock().unwrap().iter().any(|s| s == "set_focus"),
        "単一ペインで set_focus が届いてはいけない"
    );
}

/// 即時フィルターの入力モード中に [`menu::IDM_PANE_FOCUS_OTHER`] を押しても、フィルターは
/// **元のペインに結びついたまま**持ち越され、あとの `Esc` が元のペインを解除すること（#2216）。
///
/// PR #2214 は `F6` の入口でモードを畳んで塞いでいた（畳まないと、当時の `deactivate` が
/// **新しいアクティブペイン**の一覧へ `set_filter(None)` を掛け、元のペインが帯に何も出ないまま
/// 絞り込まれたままになった）。#2216 で解除先が起点の一覧になったので `F6` は畳まず、
/// 「絞り込んだ一覧を見ながら反対側を操作する」用途を通す。移った直後にどちらの一覧にも
/// `set_filter(None)` が飛ばないこと、その後の解除が元のペイン（0）にだけ届くことで固定する。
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
        "前提: フィルター入力モード"
    );
    // 前提の `set_filter(Some)` を観測から除く。
    calls[0].lock().unwrap().clear();

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Filter,
        "フィルターは元のペインに結びついたまま残るべき"
    );
    for (i, pane_calls) in calls.iter().enumerate() {
        assert!(
            !pane_calls
                .lock()
                .unwrap()
                .iter()
                .any(|s| s == "set_filter(None)"),
            "移った時点でペイン {i} の一覧へフィルター解除が届いてはいけない: {:?}",
            pane_calls.lock().unwrap()
        );
    }
    assert!(
        pane0_list_view(&setup).filter_active(),
        "元のペイン（0）の絞り込みは残っているべき"
    );

    // 反対側にいる状態での解除（`Esc`）は起点＝元のペインに届く。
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
        "元のペイン（0）の一覧へフィルター解除が届くべき: {:?}",
        calls[0].lock().unwrap()
    );
    assert!(
        !calls[1]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_filter(None)"),
        "移動先のペイン（1）の一覧へフィルター解除が届いてはいけない"
    );
}

/// タブ一覧（#1392）の入力モード中に [`menu::IDM_PANE_FOCUS_OTHER`] を押すと畳んでから移る。
/// ペインに結びつかないモード（Command / Tabs）は `dismiss_pane_unbound_modes` が「畳む」側に
/// 分類しているべきで、漏れると帯にタブ候補のドロップダウンが残ったままアクティブペインだけが移る（フィルターと
/// 違い、起点の一覧に結びついて持ち越す意味が無い）。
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
        "前提: タブ一覧モード"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_OTHER as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Breadcrumb,
        "移る前にタブ一覧モードを畳むべき"
    );
    assert!(
        setup.state.ui.ui_components.omnibar_tab_results.is_empty(),
        "畳んだら候補の列も捨てる"
    );
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
}

/// 場所へ移動（#1425）: [`menu::IDM_NAV_GO_TO_PLACE`] で `Go` モードが開き、候補の先頭に
/// 登録フォルダーが並ぶ。照合語でその行に絞って確定すると、モードを畳んでからアクティブペインが
/// その場所へ移動する。候補の列と COMBOBOX の行は同じ件数で揃っている。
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
        "実行対象の列と COMBOBOX の行数が揃っているべき"
    );
    assert!(
        items.first().is_some_and(|i| i.contains("GoTarget")),
        "先頭は登録フォルダーの行: {items:?}"
    );

    address_bar.set_path("gotarget");
    OmnibarController::on_go_query_changed(&mut setup.state);
    assert_eq!(address_bar.items().len(), 1, "照合語で 1 行に絞られる");

    OmnibarController::execute_selected_go(&mut setup.state, window);

    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::Breadcrumb,
        "確定したら畳む"
    );
    assert!(setup.state.ui.ui_components.omnibar_go_rows.is_empty());
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("選んだ場所への列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string(r"C:\go_target"),
        "登録フォルダーの場所へ移動すべき"
    );
}

/// 場所へ移動（#1425）の行を、照合語で 1 行に絞ってから確定する。絞った結果が 1 行であることと、
/// その行のラベルを返す（確定前に読む）。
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
    assert_eq!(items.len(), 1, "'{query}' で 1 行に絞られる前提: {items:?}");
    OmnibarController::execute_selected_go(&mut setup.state, window);
    items[0].clone()
}

/// ドライブの行は #1350 の入場規則で入り、行に併記した場所と実際の行き先が一致する：
/// 別のドライブに居れば記憶先へ、記憶を無効にすればルートへ（どちらも併記がそれに従う）。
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
            "remember={remember}: 併記は行き先に従うべき: {label}"
        );
        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("ドライブへの列挙要求が投入されるべき");
        assert_eq!(
            requested,
            VirtualPath::from_string(expected),
            "remember={remember}"
        );
    }
}

/// ピン留めしたドライブのルートは、ホームのピン留めから開くのと同じく記憶先へ入る（#1350）。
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
        "ピンの行が当たる前提（モックのドライブは C: だけ）: {label}"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string(r"E:\photos"));
}

/// [`menu::IDM_PANE_FOCUS_LEFT`] / [`menu::IDM_PANE_FOCUS_RIGHT`] は絶対指定（#1404）。
/// 右は単一ペイン表示では警告トーストで何もしないが、**左はペイン 0 が常に在るので単一ペインでも
/// 実行される**——トーストで止まらず `set_focus` まで届くことを見る。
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
        "LEFT はペイン 0 へ set_focus を届けるべき"
    );

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_PANE_FOCUS_RIGHT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(setup.state.ui.pane_manager.active_pane_index(), 1);
    assert!(
        calls[1].lock().unwrap().iter().any(|s| s == "set_focus"),
        "RIGHT はペイン 1 へ set_focus を届けるべき"
    );

    // 単一ペイン表示: RIGHT はペイン 1 が無いので警告トーストで何もしない。
    let mut single = TestSetup::new();
    let single_calls = single.attach_focus_probes();

    let res =
        NavigationHandler::handle(window, &mut single.state, menu::IDM_PANE_FOCUS_RIGHT as u32);
    assert_eq!(res, Some(LRESULT(0)));
    assert_eq!(
        single.state.ui.pane_manager.active_pane_index(),
        0,
        "単一ペインの RIGHT はアクティブペインを動かさないべき"
    );
    assert!(
        !single_calls[0]
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "set_focus"),
        "単一ペインの RIGHT で set_focus が届いてはいけない"
    );

    // 単一ペイン表示: LEFT はペイン 0 が常に在るので、トーストではなく実行される。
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
        "単一ペインでも LEFT はペイン 0 へ set_focus を届けるべき"
    );
}

/// 履歴を 2 段積んでからアクティブペインを `C:\test_dir` へ戻す（#900 のテスト前提）。
///
/// 初期パス `C:\` は `MockFileSystem` に実体が無く列挙できないため、履歴の起点には使えない。
/// 実体のある 2 フォルダーを経由して積む。
fn setup_with_history() -> TestSetup {
    use crate::presentation::windows::window_state::NavigationController;

    let mut setup = TestSetup::new();
    for path in ["C:\\test_dir", "C:\\other_dir"] {
        NavigationController::set_path(&mut setup.state, 0, VirtualPath::from_string(path))
            .expect("履歴を積めるべき");
    }
    setup
}

/// マウスの戻るボタン（[`menu::IDM_NAV_BACK`]）で、アクティブペインが履歴の一つ前へ
/// ナビゲートすること（#900）。投入された列挙要求のパスで結線を観測する。
#[test]
fn nav_back_navigates_the_active_pane_to_the_previous_history_entry() {
    let mut setup = setup_with_history();
    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_BACK as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("履歴の一つ前への列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("C:\\test_dir"),
        "一つ前の履歴へ戻るべき"
    );
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "アクティブタブに列挙ジョブが載るべき"
    );
}

/// マウスの進むボタン（[`menu::IDM_NAV_FORWARD`]）は逆方向へ進むこと（#900）。
/// 戻ると取り違えていないことを固定する。
#[test]
fn nav_forward_navigates_the_active_pane_to_the_next_history_entry() {
    let mut setup = setup_with_history();
    // 進み先を作る。同期 `go_back` は列挙成功時のみ index を確定するため、実体のある
    // `C:\test_dir` へ戻ることで履歴位置が 1 つ手前に確定する。
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .go_back()
        .expect("実体のあるフォルダーへは戻れるべき");
    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .can_go_forward(),
        "戻った直後は進み先があるべき"
    );

    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_FORWARD as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("履歴の一つ先への列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("C:\\other_dir"),
        "一つ先の履歴へ進むべき"
    );
}

/// 進み先が無い状態で「進む」を実行しても落ちず、現在パスの再列挙へフォールバックすること
/// （#900）。`prepare_go_forward` の `peek_forward == None` 分岐を固定する。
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
        "履歴の末尾に居るので進み先は無いはず"
    );

    let requested_paths = setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_FORWARD as u32);
    assert_eq!(res, Some(LRESULT(0)));

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("再列挙の要求が投入されるべき");
    assert_eq!(requested, current, "現在パスの再列挙にとどまるべき");
}

/// 履歴の一覧ポップアップ（#1389）はここへディスパッチされること。実際に開くのはポップアップ
/// を投函してから（#1725）で、投函先の HWND が null のテストではここで完結する——他の投函系
/// コマンド（[`AppMessage::ShowPopupMenu`](crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu)
/// 経由のもの）のテストと同じ形。
#[test]
fn nav_history_list_is_dispatched_to_its_handler() {
    let mut setup = setup_with_history();
    let window = HWND(std::ptr::null_mut());

    let res =
        NavigationHandler::handle(window, &mut setup.state, menu::IDM_NAV_HISTORY_LIST as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
}

/// シングルペイン表示では相手のペインが無いため、コマンドは消費するがナビゲートしないこと
/// （同期は #869、交換は #1393）。どちらもトーストで知らせて何もしない。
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
        assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    }

    assert!(
        setup.state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "シングルペインでは列挙を投入しないべき"
    );
    assert!(
        requested_paths
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "シングルペインでは列挙要求は飛ばないべき"
    );
}

// ---- フォルダー比較マーク（#861）----
//
// 比較判定そのものは `folder_compare` の、チェック集合への反映は `ItemListController` の単体
// テストが押さえる。ここでは「コマンド id → 逆ペインの一覧を索引化 → ダイアログ → アクティブ
// ペインのマーク」という実経路が繋がっていること（比較の向きを取り違えていないこと）を見る。

/// 表示順を自分で決めるため、モデルへ渡す順に並べる前提のヘルパ。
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

/// アクティブペイン: 0=`..` / 1=only.txt（逆ペインに無い）/ 2=new.txt（逆ペインより新しい）/
/// 3=same.txt（同一）。逆ペインは new.txt（古い）と same.txt。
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

/// アクティブペインの `list_view` の表示順 `index` がチェックされているか。
fn is_checked(setup: &TestSetup, pane: usize, index: i32) -> bool {
    setup.state.ui.pane_manager.panes[pane]
        .active_tab()
        .list_view
        .as_ref()
        .expect("ビューが据えられているべき")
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

    assert!(!is_checked(&setup, 0, 0), "`..` はマークしないべき");
    assert!(
        is_checked(&setup, 0, 1),
        "逆ペインに無い項目はマークされるべき"
    );
    assert!(
        is_checked(&setup, 0, 2),
        "逆ペインより新しい項目はマークされるべき"
    );
    assert!(!is_checked(&setup, 0, 3), "同一の項目はマークしないべき");
    // 比較相手は逆ペイン。ダイアログに渡ったパスで向きを固定する。
    assert_eq!(
        dialogs.compare_other_path.lock().unwrap().as_deref(),
        Some(
            setup.state.ui.pane_manager.panes[1]
                .get_current_path()
                .address_bar_path()
                .as_str()
        )
    );
    // 逆ペイン側のマークは触らない。
    assert!(!is_checked(&setup, 1, 1));
}

#[test]
fn compare_mark_sees_rows_hidden_by_the_other_panes_filter() {
    // 逆ペインで絞り込み中でも、比較の相手は「実在する項目」。隠れているだけの same.txt を
    // 「逆ペインに無い」とマークすると、そのまま差分コピーへ進んで上書き事故になる。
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
        "逆ペインのフィルターで隠れているだけの同名項目を欠落扱いにしてはならない"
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
            "キャンセル時はマークしないべき"
        );
    }
}

#[test]
fn compare_mark_remembers_the_last_criteria_for_the_next_run() {
    // 選んだ条件は次回ダイアログの初期値として覚える（同じ条件で別フォルダーを見ていく用途）。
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
    // シングルペインでは比較相手が無い。ダイアログも出さずにコマンドだけ消費する。
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    assert_eq!(setup.state.ui.pane_manager.panes.len(), 1);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert!(
        dialogs.compare_other_path.lock().unwrap().is_none(),
        "シングルペインでは条件ダイアログを出さないべき"
    );
}

/// 自ペイン・逆ペインのどちらかが合成ビュー（検索結果・タグ集約）なら、条件ダイアログを
/// 出さずに断る（#2283）。比較は相手を名前で引くため、合成ビューでは別フォルダーの同名
/// ファイルが逆ペインの同じ 1 件と突き合わされる。対照は
/// `compare_mark_checks_items_missing_or_newer_than_the_other_pane`（同じ一覧で通常の
/// フォルダーならマークされる）。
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
    // (逆ペインが検索結果) / (自ペインがタグ集約)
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
        assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
        assert!(
            dialogs.compare_other_path.lock().unwrap().is_none(),
            "{path:?} がペイン {pane} にあるときは条件ダイアログを出さないべき"
        );
        for index in 0..4 {
            assert!(
                !is_checked(&setup, 0, index),
                "{path:?} がペイン {pane} にあるときはマークしないべき"
            );
        }
    }
}

/// セクション見出し（`pinned://` / `drives://`）がどちら側にあっても、条件ダイアログを出さずに
/// 断る（#2289）。並んでいるのは別々の場所にあるフォルダーで、その名前を実フォルダーの名前と
/// 突き合わせる意味が無い。判定はフォルダーの同期と同じ `is_non_folder_listing`。対照は
/// `compare_mark_checks_items_missing_or_newer_than_the_other_pane`。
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
            assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
            assert!(
                dialogs.compare_other_path.lock().unwrap().is_none(),
                "{section} がペイン {pane} にあるときは条件ダイアログを出さないべき"
            );
            for index in 0..4 {
                assert!(
                    !is_checked(&setup, 0, index),
                    "{section} がペイン {pane} にあるときはマークしないべき"
                );
            }
        }
    }
}

/// ファイルシステムでない Shell 名前空間（PC・コントロールパネル）がどちら側にあっても、条件
/// ダイアログを出さずに断る（#2298）。並ぶのはドライブやアプレットで、その名前を実フォルダーの
/// 名前と突き合わせる意味が無い。実フォルダーへ解決する Shell（`shell:SendTo`）は述語の
/// テスト（`test_is_non_folder_listing_covers_tag_views_but_not_real_children`）で受け付ける側を縛る。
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
            assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
            assert!(
                dialogs.compare_other_path.lock().unwrap().is_none(),
                "{shell} がペイン {pane} にあるときは条件ダイアログを出さないべき"
            );
            for index in 0..4 {
                assert!(
                    !is_checked(&setup, 0, index),
                    "{shell} がペイン {pane} にあるときはマークしないべき"
                );
            }
        }
    }
}

/// 条件ダイアログを開いている間にどちらかのペインの一覧が変わったら、確定してもマークしない
/// （#2283）。開く前の合成ビュー判定と索引は開いた時点の一覧のもので、自ペインが検索結果へ
/// 変われば同名の別ファイルへ、逆ペインが変われば旧索引との比較でマークが付いてしまう。
#[test]
fn compare_mark_skips_marking_when_a_pane_moved_while_the_dialog_was_open() {
    use crate::domain::virtual_path::SearchQuery;

    let search = VirtualPath::Search {
        base: Box::new(VirtualPath::from_string("C:\\test_dir")),
        query: Box::new(SearchQuery::new("txt")),
    };
    // (自ペインが検索結果へ) / (逆ペインが別フォルダーへ)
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
            "前提: 開く時点では通常のフォルダー同士なので条件ダイアログは出る"
        );
        for index in 0..4 {
            assert!(
                !is_checked(&setup, 0, index),
                "モーダル中にペイン {pane} が {path:?} へ移ったらマークしないべき"
            );
        }
    }
}

// ---- フォルダー比較マークの条件拡充（#1349）----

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

/// 読まない条件だけならジョブを投げず、その場でマークする。
#[test]
fn compare_mark_without_content_condition_marks_at_once() {
    let (mut setup, dialogs) = setup_compare_panes();
    dialogs.push_compare_result(Some(criteria_only(|c| c.exists = true)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });

    assert!(
        !is_checked(&setup, 0, 1),
        "逆ペインに無い項目は「ある」に該当しないべき"
    );
    assert!(is_checked(&setup, 0, 2), "両方にある項目はマークされるべき");
    assert!(is_checked(&setup, 0, 3), "両方にある項目はマークされるべき");
    assert!(setup.state.ui.pending_compare_mark.is_empty());
}

/// 左右で実体の違う同名ファイルを並べる。a.txt は内容一致、b.txt は同サイズで内容違い、
/// c.txt はサイズ違い（内容比較の対象外）。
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

/// 「内容が一致」は同名・同サイズの組だけをジョブで比べ、完了後に一致したものだけをマークする。
///
/// 左右のパスを別にしてあるので、比較の相手を取り違える（自分自身と比べる）と b.txt まで
/// 一致に見えて落ちる。
#[test]
fn compare_mark_by_content_marks_only_identical_files_after_the_job() {
    let (mut setup, dialogs) = setup_content_compare_panes();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    dialogs.push_compare_result(Some(criteria_only(|c| c.content_equal = true)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_COMPARE_MARK as u32)
    });
    // ジョブが終わるまではマークしない。
    assert!(!is_checked(&setup, 0, 1));
    let id = *setup
        .state
        .ui
        .pending_compare_mark
        .keys()
        .next()
        .expect("内容比較ジョブの待ち情報が登録されるべき");
    notifier.wait_for_completion(crate::application::job_manager::file_op::COMPARE_CONTENT);
    let pending = setup.state.ui.pending_compare_mark.remove(&id).unwrap();
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        is_checked(&setup, 0, 1),
        "内容が一致する a.txt はマークされるべき"
    );
    assert!(
        !is_checked(&setup, 0, 2),
        "内容の違う b.txt はマークしないべき"
    );
    assert!(
        !is_checked(&setup, 0, 3),
        "サイズの違う c.txt はマークしないべき"
    );
}

/// 自ペインに同名・同サイズの行が 2 つ並ぶ（検索結果）とき、内容が一致した行だけをマークする。
///
/// 判定を名前で記録すると、y の readme.txt（中身が違う）まで x の判定に引きずられてマーク
/// され、重複の削除に使えば重複でないものまで消える。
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
        .expect("内容比較ジョブの待ち情報が登録されるべき");
    notifier.wait_for_completion(crate::application::job_manager::file_op::COMPARE_CONTENT);
    let pending = setup.state.ui.pending_compare_mark.remove(&id).unwrap();
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        is_checked(&setup, 0, 1),
        "内容が一致する x はマークされるべき"
    );
    assert!(
        !is_checked(&setup, 0, 2),
        "中身の違う同名の y はマークしないべき"
    );
}

/// 同名・同サイズの組が 1 つも無ければ、読むものが無いのでジョブを投げずに済ませる。
#[test]
fn compare_mark_by_content_without_pairs_does_not_submit_a_job() {
    let (mut setup, dialogs) = setup_compare_panes();
    // `..` 以外の全行が逆ペインに無い名前。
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
    assert!(is_checked(&setup, 0, 1), "ほかの条件はその場で効くべき");
}

/// 投入時にペインへ出ていた一覧を、パスだけ差し替えて組む（タブは現在のもの）。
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

/// 両ペインの現在のパス。
fn current_paths(setup: &TestSetup) -> (VirtualPath, VirtualPath) {
    let panes = &setup.state.ui.pane_manager.panes;
    (
        panes[0].get_current_path().clone(),
        panes[1].get_current_path().clone(),
    )
}

/// 完了時の待ち情報を手で組む（投入時の自ペイン・逆ペインのパスは引数で与える）。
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

/// 比較中に一覧が別のフォルダーへ移っていたら付けない。名前で付けるので、移った先の同名
/// ファイルへマークが飛ぶ。
#[test]
fn compare_mark_by_content_skips_marking_when_the_view_moved() {
    let (mut setup, _dialogs) = setup_content_compare_panes();
    let elsewhere = VirtualPath::from_physical(std::path::PathBuf::from(r"C:\elsewhere"));
    let (_, other_now) = current_paths(&setup);
    let pending = pending_compare_mark(&setup, elsewhere, other_now, &[r"C:\left\a.txt"]);

    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        !is_checked(&setup, 0, 1),
        "一覧が変わっていたらマークしないべき"
    );
}

/// 比較中に**逆ペインだけ**が別のフォルダーへ移っていても付けない。索引と比べた中身は
/// 旧フォルダーのもので、いま画面に出ている相手と見比べた結果ではない（PR#2282 レビュー P2）。
#[test]
fn compare_mark_by_content_skips_marking_when_the_other_pane_moved() {
    let (mut setup, _dialogs) = setup_content_compare_panes();
    let elsewhere = VirtualPath::from_physical(std::path::PathBuf::from(r"C:\elsewhere"));
    let (own_now, _) = current_paths(&setup);
    let pending = pending_compare_mark(&setup, own_now, elsewhere, &[r"C:\left\a.txt"]);

    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));

    assert!(
        !is_checked(&setup, 0, 1),
        "逆ペインの一覧が変わっていたらマークしないべき"
    );
}

/// 中止したジョブの結果ではマークしない（調べていない組が「一致しない」側に紛れる）。
/// 同じ待ち情報で `Ok` なら付くことも確かめ、照合の材料が正しいことを担保する。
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
    assert!(!is_checked(&setup, 0, 1), "中止したらマークしないべき");

    let pending = pending_compare_mark(&setup, own_now, other_now, &[r"C:\left\a.txt"]);
    FolderCompareController::on_content_compare_complete(&mut setup.state, pending, &Ok(()));
    assert!(
        is_checked(&setup, 0, 1),
        "同じ材料で完了すればマークされるべき"
    );
}

// ---- フォルダーの同期（#940） ----

/// 走査ジョブの完了待ち情報を、走査済みの差分で組む。
///
/// 走査そのものは `SyncScanJob` 側でテストしてあるので、ここは「差分が揃ったあと」の
/// プレビュー → 実行の経路だけを見る。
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

/// 「左にしか無い a.txt」だけの走査結果。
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
                    .expect("配下を持つ場所"),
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
        }],
        skipped_links: 0,
        unreadable: 0,
        compared_content: false,
        unreadable_files: 0,
    }
}

#[test]
fn folder_sync_needs_two_panes() {
    // 単一ペインでは同期相手が無い。走査ジョブを投げてはならない。
    let mut setup = TestSetup::new();
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert!(setup.state.ui.pending_folder_sync.is_empty());
}

#[test]
fn folder_sync_scans_from_the_active_pane_toward_the_other() {
    // 向きはアクティブペイン → 逆ペイン。逆だと同期のたびに上書きの向きが入れ替わる。
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\other_dir");
    // アクティブペインの初期位置はドライブ直下で、逆ペインを配下に持つ＝入口で拒否される
    // 構成になる。重なりの無い 2 フォルダーへ寄せてから走査させる。
    crate::presentation::windows::window_state::NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("アクティブペインを別フォルダーへ寄せられるべき");
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    let pending = setup
        .state
        .ui
        .pending_folder_sync
        .values()
        .next()
        .expect("走査ジョブの待ち情報が登録されるべき");
    let panes = &setup.state.ui.pane_manager.panes;
    assert_eq!(&pending.source_root, panes[0].get_current_path());
    assert_eq!(&pending.target_root, panes[1].get_current_path());
}

#[test]
fn folder_sync_refuses_overlapping_folders() {
    // 逆ペインがアクティブペインの親だと、ミラーは「右にしか無い」項目としてアクティブ
    // ペイン自身を消しにかかる（実行は削除が先）。走査すら始めてはいけない。
    // アクティブペインはドライブ直下（初期位置）、逆ペインはその配下という入れ子の構成。
    let mut setup = TestSetup::new();
    setup.make_dual_panes("C:\\test_dir");
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FOLDER_SYNC as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert!(
        setup.state.ui.pending_folder_sync.is_empty(),
        "入れ子の組み合わせでは走査を投入しないべき"
    );
}

#[test]
fn folder_sync_previews_unreadable_branches_even_without_differences() {
    // 走査できなかった枝がある以上、プレビューは不完全。「差分はありません」で終えると
    // 読めなかった部分まで同期済みだと誤解させるため、件数を示すプレビューを出す。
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

/// 走査結果 `scan` でプレビューが開いたか（開いたなら渡された走査結果）。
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
    // 内容まで比べて差分ゼロなら、空の一覧を閉じるだけの操作をさせない。結果は toast で返す。
    assert_eq!(
        previewed_scan(SyncScan {
            compared_content: true,
            ..SyncScan::default()
        }),
        None
    );
}

/// 内容まで比べていない走査で差分ゼロなら、空でもプレビューを開く（#1383 PR#2731 レビュー）。
///
/// 日付・サイズが同じで中身だけ違うファイルは、内容比較なしの走査では差分に現れない。
/// 「内容も比較」はプレビューにしか無いので、ここで toast で閉じるとその比較を始める入口が
/// 無くなる。落ちる条件: 差分ゼロの判定が `compared_content` を見ない。
#[test]
fn folder_sync_previews_an_empty_scan_that_did_not_compare_content() {
    let scan = SyncScan::default();
    assert_eq!(previewed_scan(scan.clone()), Some(scan));
}

/// 内容を読めなかったファイルしか無くても「差分はありません」で終えない（#1383 PR#2731 レビュー）。
///
/// 日付・サイズが同じで内容を読めなかった組は一覧から外れ、件数だけが残る。toast で閉じると
/// 一致を確かめたように見える。落ちる条件: 差分ゼロの判定が `unreadable_files` を見ない。
#[test]
fn folder_sync_previews_files_whose_content_could_not_be_read() {
    let scan = SyncScan {
        compared_content: true,
        unreadable_files: 1,
        ..SyncScan::default()
    };
    assert_eq!(previewed_scan(scan.clone()), Some(scan));
}

/// 同期対象から外したリンクしか無くても「差分はありません」で終えない（#2732）。
///
/// 左の実フォルダーと組になった右のジャンクションは中へ降りず、行を出さずに件数だけが残る。
/// toast で閉じると左の中身ごと同期済みに見える。落ちる条件: 差分ゼロの判定が
/// `skipped_links` を見ない。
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
    // 同じモードで別フォルダーを同期していくのが主用途。次回の初期値に使う。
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
    // キャンセルは「このモードでよい」という意思表示ではない。前回の選択を上書きしない。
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

/// 「内容も比較」の切り替え（#1383）は、選択を覚えたうえで**同じ起点の走査を投入し直し**、
/// 行ごとの上書きを次のプレビューへ持ち越す。
///
/// 落ちる条件: `Rescan` をキャンセル扱いにする／上書きを `pending` へ載せない／選択を
/// `sync_options` へ書かない（書かないと再走査が内容を読まない）。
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
        .expect("再走査が投入されるべき");
    assert_eq!(resubmitted.overrides, overrides);
    assert_eq!(resubmitted.source_root, source_root);
    assert_eq!(resubmitted.target_root, target_root);
}

/// プレビューには、セッションで覚えたモード・オプションと持ち越した上書きがそのまま渡る（#1383）。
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

/// 実行したプランのオプションも次回の初期値として覚える（#1383。`sync_mode` と同じ扱い）。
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

// ===== ディスパッチ網羅（#1197）=====

/// 意図的にディスパッチを持たないコマンド id と、その理由。
///
/// 「メニューに項目はあるのに押しても無反応」を許すのはここに挙げた id だけ。追加するなら
/// **理由を書く**（暗黙のすり抜けを残さないため）。理由が「まだ実装していない」なら、それは
/// allowlist ではなく配線側で直す話。
const UNDISPATCHED_ON_PURPOSE: &[(usize, &str)] = &[
    (
        menu::IDM_VIEW_COL_NAME,
        "名前列は必須（列ゼロ防止）。列ヘッダーメニューにはチェック済・無効の項目として\
         載せるだけで、選択できずコマンドを発火しない（main_window_actions.rs の add_check_item）",
    ),
    (
        menu::IDM_VIEW_COL_AUTOFIT,
        "列幅オートフィット（#1499）。対象列は右クリックした座標から決まるので、コマンド id \
         では運べない（#1440）。ポップアップの payload に安定 ID を載せてメニューを閉じた直後に\
         `show_column_menu` の act が実行する（WM_COMMAND へは流さない）",
    ),
    (
        menu::IDM_VIEW_COL_AUTOFIT_ALL,
        "全列オートフィット（#1499）。1 列版と同じ act で処理するため、対を分けずにここへ置く\
         （片方だけ WM_COMMAND 経由にすると同じ操作が 2 経路に割れる）",
    ),
    (
        menu::IDM_TAB_COLOR_NONE,
        "タブの色（#1437）はタブの右クリックメニュー専用。対象は押したタブなのでコマンド id \
         では運べず（#1440）、TabMenuCommand（TabMenuAction::SetColor）で配送する",
    ),
    (
        menu::IDM_TAB_COLOR_RED,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_ORANGE,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_YELLOW,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_GREEN,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_BLUE,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_PURPLE,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
    (
        menu::IDM_TAB_COLOR_GRAY,
        "タブの色（#1437）。IDM_TAB_COLOR_NONE と同じ理由で TabMenuCommand 経由",
    ),
];

/// 定義済みのコマンド id がすべてどれかのハンドラーへ到達すること（#1197）。
///
/// #1183 の `IDM_HELP_ABOUT` は id 定義・`MENUBAR` 掲載・`COMMANDS` 登録まで揃っていたのに
/// `command_handler` のどこにも分岐が無く、コンパイルも clippy も `cargo test` も全緑のまま
/// 実機でだけ「押しても何も起きない」として現れた。既存の id 検査はどれも形式面（重複・
/// 採番・帯の境界・定義場所・キーの接頭辞）しか見ておらず、**実際にディスパッチされるかを
/// 見るものが 1 本も無かった**。
///
/// 基準を `ALL_MENU_IDS` にしているのは、`MENUBAR` 掲載 ∪ `COMMANDS` 登録 ∪ `BINDINGS` 束縛の
/// **上位集合**だから（3 経路とも `IDM_*` 定数を参照するので構造的に部分集合になる）。
/// どの経路から足しても漏れなく引っかかる。
///
/// ハンドラーは一度も呼ばない。総当たりで実行する形はモーダルダイアログや実ファイル操作へ
/// 到達してテストが復帰しなくなる（`TestSetup` が本物の `WindowsDialogService` を差し替えて
/// いるのと同じ理由）。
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
        "コマンド id が定義されているのに command_handler のどれにも分岐が無い: {missing:?}。\
         メニューやパレットには出るのに押しても無反応になる（#1183）。該当ハンドラーの \
         dispatch_commands! へアームを足すか、意図的に無配線なら \
         UNDISPATCHED_ON_PURPOSE へ理由付きで載せること"
    );
}

/// allowlist に居座りが無いこと（#1197）。
///
/// 後から配線されたのに allowlist へ残っていると、その id は網羅検査の対象外のままになる。
#[test]
fn undispatched_allowlist_has_no_stale_entries() {
    let handled: std::collections::HashSet<usize> = super::HANDLED_ID_TABLES
        .iter()
        .flat_map(|ids| ids.iter().copied())
        .collect();

    for &(id, reason) in UNDISPATCHED_ON_PURPOSE {
        assert!(
            !handled.contains(&id),
            "id={id} は配線済みなので UNDISPATCHED_ON_PURPOSE から外すこと（理由: {reason}）"
        );
        assert!(
            menu::ALL_MENU_IDS.iter().any(|&(_, defined)| defined == id),
            "id={id} は定義済みの IDM_* ではない（define_menu_ids! から消えた？）"
        );
    }
}

/// 各ハンドラーの `HANDLED_IDS` が互いに素であること（#1197）。
///
/// チェーンは先に置いたハンドラーが勝つため、重なった id は後段が沈黙する。`HANDLED_IDS` は
/// 分岐そのものから導出されるので、重なりはそのまま「2 か所に実装がある」ことを意味する。
#[test]
fn handler_id_tables_do_not_overlap() {
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for ids in super::HANDLED_ID_TABLES {
        for &id in *ids {
            assert!(
                seen.insert(id),
                "id={id} が複数のハンドラーの HANDLED_IDS に載っている（後段が沈黙する）"
            );
        }
    }
}

// ---- ファイル検証（#643） ----

/// アクティブペインの一覧へ項目を据え、指定 index をチェック（複数選択）する。
///
/// `get_selected_file_items` はチェック済みを優先し、無ければフォーカス行へフォールバック
/// するので、複数選択を作るにはチェック側を触る必要がある。
fn attach_checked_items(setup: &mut TestSetup, items: Vec<FileItem>, checked: &[i32]) {
    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(items)));
    *view.checked_indices.lock().unwrap() = checked.to_vec();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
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

/// メニュー / パレットからの id がコントローラーへ届き、選択したファイルが計算される。
///
/// **フォルダーは対象から落とす**（中身の再帰ハッシュという別機能に化ける）。ジョブが実際に
/// 何を読んだかまで見るので、入口のフィルターが効いていなければ落ちる。待ちは固定 sleep では
/// なく完了通知（#1076 / #1143）。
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
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");

    let pending = setup
        .state
        .ui
        .pending_file_verify
        .values()
        .next()
        .expect("計算ジョブの待ち情報が登録されるべき");
    let collected = pending.collected.clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::HASH_FILES);

    let entries = collected.lock().unwrap().clone();
    assert_eq!(
        entries
            .iter()
            .map(|e| e.target.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.bin"],
        "フォルダーは対象から落とすべき"
    );
    // 実際に読んだのは選んだファイルだけ（入口のフィルターが効いていることの本体）。
    //
    // **結果そのものは assert しない。** このペインは物理パス（`C:\test_dir`）を名乗る
    // モック FS なので、署名検証には本物の `AuthenticodeVerifier` が刺さる。実在しない
    // パスでは実体の目印が撮れず、#1240 の「確かめられないものを確かめたことにしない」
    // 規則どおりエントリは不確定になる（その規則自体は job 側のテストが押さえている）。
    assert!(
        setup
            .fs
            .get_calls()
            .contains(&CallLog::OpenRead(std::path::PathBuf::from(
                r"C:\test_dir\a.bin"
            ))),
        "選んだファイルを読んでいない: {:?}",
        setup.fs.get_calls()
    );
}

/// フォルダーしか選んでいなければジョブを起こさない。
///
/// 投げてしまうと進捗ダイアログが開いて即閉じ、結果も出ない（何も起きなかったように見える）。
#[test]
fn file_verify_does_not_submit_a_job_when_only_folders_are_selected() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_dir("sub")], &[0]);
    setup.attach_job_manager();
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_FILE_VERIFY as u32);
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert!(
        setup.state.ui.pending_file_verify.is_empty(),
        "対象が無いのにジョブを投入してはならない"
    );
}

/// `..` を対象にしない（#1113 と同じ入口ガード）。`..` の `FileItem` は path が親フォルダー
/// 自身なので、通すとカレントの親フォルダーを読みにいく。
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
        "`..` に対して計算を始めてはならない"
    );
}

/// 計算が終わったら結果ダイアログへ、集めたものがそのまま渡る。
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
    assert_eq!(calls.len(), 1, "結果ダイアログが 1 回開くべき");
    assert_eq!(calls[0].len(), 1);
    assert_eq!(calls[0][0].target.name, "a.bin");
    // 「署名を検証する対象だったか」はダイアログの文言を分ける（#1240）。結果からは
    // 導けないので、投入時の判断がそのまま渡ることを見る。
    assert_eq!(
        *dialogs.file_verify_signature_checked.lock().unwrap(),
        vec![true]
    );
}

/// 1 件も集まっていなければダイアログを出さない（閉じるだけの空の一覧になる）。
///
/// 投入直後にキャンセルされた場合に起こりうる。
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
        "結果が無いのにダイアログを開いてはならない"
    );
}

// ---- チェックサムファイル（#1391） ----

/// ペインの現在地を項目のフォルダー（`C:\test_dir`）へ置く。TestSetup の既定の現在地は
/// `C:\` で、モック FS はそこを列挙できない（書き出し先・検証の基準は現在地なので要る）。
fn enter_test_dir(setup: &mut TestSetup) {
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(VirtualPath::from_physical(std::path::PathBuf::from(
            r"C:\test_dir",
        )));
}

/// 作成: id がコントローラーへ届き、オプションダイアログの確定値でジョブが走り、選んだ
/// ファイルだけ（フォルダーは落とす）のチェックサムファイルが現在地へ書かれる。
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
    assert_eq!(calls.len(), 1, "オプションダイアログが 1 回開くべき");
    assert_eq!(calls[0].file_count, 1, "フォルダーは対象から落とすべき");
    assert_eq!(calls[0].single_name.as_deref(), Some("a.bin"));
    assert_eq!(
        setup.state.ui.pending_create_checksum.len(),
        1,
        "完了待ちに載るべき"
    );

    notifier.wait_for_completion(crate::application::job_manager::file_op::CREATE_CHECKSUM);
    let written = setup
        .fs
        .get_write_data(&std::path::PathBuf::from(r"C:\test_dir\out.sha256"))
        .expect("チェックサムファイルが現在地へ書かれるべき");
    assert_eq!(
        String::from_utf8(written).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *a.bin\n"
    );
}

/// 作成: SFV で `;` から始まる名前を書こうとしたら、ジョブを投げずに断る（検証でコメントとして
/// 読み飛ばされ、黙って抜け落ちるため）。ジョブの `InvalidFileName` では理由が伝わらないので入口で。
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
        "書けない名前でジョブを投げてはならない"
    );
}

/// 作成: ファイルごとで `:` か `\` を含む名前（SFTP の `x:y.txt`・GD / SFTP の `a\b.txt`）が
/// あると、出力名 `<名前>.sha256` が出力先直下の名前にならないので、ジョブを投げずに断る（#2664）。
/// SHA-256 なので `unrepresentable_name`（SFV に固有の形）ではなく出力名の検査で止まる。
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
            "{name:?}: 出力名を作れない入力でジョブを投げてはならない"
        );
    }
}

/// 作成: まとめるで付けた名前が `:` を含むと、ジョブを投げずに断る（#2664）。ジョブの
/// `InvalidFileName` は理由を言えない。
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
        "出力先直下の名前にならない名前でジョブを投げてはならない"
    );
}

/// 作成: SFV で `\` を含む名前（リモート FS で付けられる）を書こうとしたら、ジョブを投げずに断る
/// （検証で `\` が区切りとして分割され、自分で作ったファイルを検証できないため）。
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
        "書けない名前でジョブを投げてはならない"
    );
}

/// 作成: ダイアログをキャンセルしたらジョブを起こさない。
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

/// 作成: フォルダーと `..` しか選んでいなければダイアログを出さない。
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

/// 作成: 書けない場所ではダイアログを出す前に断る。`[keybindings]` のキーは淡色の判定を
/// 通らないので、入口で塞ぐ必要がある。検索結果（合成ビュー）を例にとる。
#[test]
fn create_checksum_refuses_a_non_writable_location() {
    use crate::presentation::windows::window_state::ChecksumController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    assert!(
        ChecksumController::create_modal(&setup.state, 0).is_ok(),
        "対照: 実フォルダーでは受け付ける"
    );
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .navigator
        .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_string(
            "search://C:/test_dir?q=a",
        ));
    assert!(ChecksumController::create_modal(&setup.state, 0).is_err());
}

/// 作成: 排他的な新規作成を保証できない FS（SFTP / クラウド相当）ではダイアログを出す前に断る。
#[test]
fn create_checksum_refuses_a_fs_without_exclusive_create() {
    use crate::presentation::windows::window_state::ChecksumController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.bin", 3)], &[0]);
    setup.fs.set_exclusive_create_support(false);
    assert!(ChecksumController::create_modal(&setup.state, 0).is_err());
}

/// 作成: ファイルのリンクを含む選択は名前つきで断る（#2634）。検証はリンクを辿らないので、
/// リンク先をハッシュした行は自分で検証できない。重複除去（透過 reparse）は実体として受け付ける。
///
/// 落ちる条件: 作成側にリンクの判定が無い（どれも Ok）／属性だけで判定する（SFTP 型の
/// `Symlink` + 属性 0 が Ok）／透過 tag まで断る（重複除去が Err）。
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
        // ほかの断り（書けない場所など）と取り違えず、リンクの名前を添えていること。
        if let Err(message) = result {
            assert_eq!(
                message,
                crate::fl!("toast-checksum-create-link", name = name.as_str()),
                "{name}"
            );
        }
    }
}

// ---- テキストの文字コード・改行コード変換（#1369） ----

/// 判定 → ダイアログ → 変換: id が判定ジョブを起こし、判定結果がダイアログへ渡り、ダイアログの
/// 確定値で変換ジョブが走って、元のバイト列が `.bak` へ・変換後が元のファイルへ書かれる。
///
/// 落ちる条件: 判定の完了がダイアログへ繋がらない／ダイアログの変換元・変換先が変換ジョブへ
/// 渡らない／`.bak` を作らずに書き換える。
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
        .expect("判定ジョブが投入されるべき");
    notifier.wait_for_completion(file_op::ANALYZE_TEXT);
    let pending = setup.state.ui.pending_analyze_text.remove(&job_id).unwrap();

    with_modal_pump(&mut setup.state, |_, w| {
        TextConvertController::on_analyze_complete(w, pending)
    });

    let calls = dialogs.text_convert_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "変換ダイアログが 1 回開くべき");
    assert_eq!(calls[0].rows.len(), 1, "フォルダーは対象から落とすべき");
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
        "元のバイト列が .bak へ書かれるべき"
    );
    assert_eq!(
        setup.fs.get_write_data(&path),
        Some("日本語\n".as_bytes().to_vec()),
        "変換後の内容が元のファイルへ書かれるべき"
    );
}

/// 変換: ダイアログをキャンセルしたら変換ジョブを起こさない。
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

/// 変換: 実フォルダーでない場所（検索結果）・排他的に作れない FS では判定を始める前に断る。
/// `[keybindings]` のキーは淡色の判定を通らないので、入口で塞ぐ必要がある。
#[test]
fn convert_text_refuses_non_physical_location() {
    use crate::presentation::windows::window_state::TextConvertController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 3)], &[0]);
    assert!(
        TextConvertController::analyze_targets(&setup.state, 0).is_ok(),
        "対照: 実フォルダーでは受け付ける"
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

/// 変換: フォルダーと `..` しか選んでいなければ判定ジョブを起こさない。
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

/// 検証: id がコントローラーへ届き、ジョブが現在地を基準に解決して、完了待ちに載る。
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
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    let outcome = setup
        .state
        .ui
        .pending_verify_checksum
        .values()
        .next()
        .expect("検証ジョブの待ち情報が登録されるべき")
        .outcome
        .clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::VERIFY_CHECKSUMS);

    let outcome = outcome.lock().unwrap().clone();
    assert_eq!(outcome.rows.len(), 1);
    assert_eq!(outcome.rows[0].raw_path, "missing.bin");
    assert_eq!(outcome.rows[0].verdict, ChecksumVerdict::Missing);
}

/// 検証: 検索結果では基準のフォルダーが定まらないので断る（ジョブを起こさない）。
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

/// 検証: 完了したら結果ダイアログへ、集めたものがそのまま渡る。空なら出さない。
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
        "結果が無いのにダイアログを開いてはならない"
    );
}

// ---- 重複ファイル検索（#879） ----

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

/// 「重複ファイルの検索」を実行し、オプションダイアログの投函を配送する（製品と同じ経路）。
fn invoke_find_duplicates(setup: &mut TestSetup) {
    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_TOOLS_FIND_DUPLICATES as u32)
    });
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
}

fn pending_heading(setup: &TestSetup) -> String {
    setup
        .state
        .ui
        .pending_duplicate_scan
        .values()
        .next()
        .expect("走査ジョブの待ち情報が登録されるべき")
        .heading
        .clone()
}

/// 選択が無ければ現在フォルダー配下を探す。**選択が要らない**のがファイル検証（#643）との違い。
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

/// フォルダーをちょうど 1 つ選んでいれば、そこを起点にする。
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

/// **フォルダーを 2 つ以上選んでいるときは、選んだフォルダーすべてが起点になる。**
/// （現在フォルダーへは倒さない。入れ子の選択でも同じファイルを 2 回数えない処理は走査側が持つ。）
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
        "選んだフォルダーすべてが起点になるべき"
    );
}

/// `..` を起点にしない（#1113 / #643 と同じ入口ガード）。`..` の `FileItem` は path が
/// 親フォルダー自身なので、通すと**カレントの外**を走査する。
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
        "`..` を起点にしてはならない"
    );
}

/// フォルダーを複数選んだとき、リンク（junction・ディレクトリ symlink）のフォルダーは起点にしない。
/// `A` と `A` を指す junction `J` を両方起点にすると、`A\x` と `J\x` が同じ実体の「重複」として
/// 組になり、削除で唯一の実体が消える。1 つだけ選んだ場合は従来どおり辿る。
///
/// 落ちる条件: `choose_roots` のリンク除外を外す（見出しと確認ダイアログの起点表示にリンクが残る）。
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

    // 2 つ選択（通常 + junction）: junction は外れる。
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
        "複数選択ではリンクのフォルダーを起点にしてはならない"
    );
    assert_eq!(
        dialogs.duplicate_options_requests.lock().unwrap()[0].root_labels,
        vec![r"C:\test_dir\real".to_string()],
        "ダイアログの起点表示も外した後の一覧"
    );

    // 全部リンクの複数選択: 何も残らなければ現在フォルダー 1 つ。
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

    // 1 つだけ選んだ junction は辿ってよい（自己組は起きない）。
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

/// 基準にリンクのファイルを使わない。リンクと実体を組にして実体を消すと、リンクが宙吊りになる。
///
/// 落ちる条件: 基準候補の `is_link` 除外を外す（`reference_names` にリンクが残る）。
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

/// キャンセルなら何も投入しない。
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
        "キャンセルで走査を投入してはならない"
    );
    assert!(setup.state.ui.ui_components.duplicate_options.is_none());
}

/// 2 ペイン（逆ペインは別 FS の `C:\other_dir`）で、自ペインのファイル `a.bin` を選んだ状態。
/// 逆ペインに同内容の `dup.bin` と別内容の `other.bin` を置く。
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

/// 基準モード: 自ペインで選んだファイルの複製を**逆ペイン**から探す。削除先の FS も逆ペインのもの。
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
        .expect("走査ジョブの待ち情報が登録されるべき");
    let other_dyn: Arc<dyn crate::domain::FileSystem> = other_fs;
    assert!(
        Arc::ptr_eq(&pending.fs, &other_dyn),
        "削除先は探索先（逆ペイン）の FS であるべき"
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
        "基準を含む組が 1 つ出るべき: {scan:?}"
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

/// 確定した探し方と絞り込みは、次の要求の初期値になる。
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

/// 絞り込み文字列は走査に効く（`*.txt` なら内容が一致していても `.bin` の組は出ない）。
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
        .expect("走査ジョブの待ち情報が登録されるべき")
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
        "絞り込みが効くべき: {scan:?}"
    );
}

// ─── ファイルタイプサマリー（#1467） ───────────────────────────────────────────

use crate::presentation::windows::main_window::app_message::ModalDialogKind;

fn summary_of(kind: &ModalDialogKind) -> &crate::application::file_type_summary::FileTypeSummary {
    match kind {
        ModalDialogKind::FileTypeSummary { all, .. } => all,
        _ => panic!("ファイルタイプサマリーの材料ではない"),
    }
}

fn selected_of(
    kind: &ModalDialogKind,
) -> Option<&crate::application::file_type_summary::FileTypeSummary> {
    match kind {
        ModalDialogKind::FileTypeSummary { selected, .. } => selected.as_deref(),
        _ => panic!("ファイルタイプサマリーの材料ではない"),
    }
}

/// 一覧を数え、チェックがあればチェックぶんも一緒に載せる。
///
/// 配送先が足場から回せない（自前のウィンドウで `run_modal_loop` を回す）ので、投函の材料を
/// 組む側で固定する（`crate::tests::modal_pump` のモジュールコメント）。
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
        // `c.zip` にチェックを付けている状態。
        &[3],
    );

    let kind = FileOpsHandler::file_type_summary_modal(&setup.state, 0)
        .expect("数えられる項目があるので材料が組まれるべき");

    let all = summary_of(&kind);
    assert_eq!(all.total_count, 4, "フォルダーも件数には数える");
    assert_eq!(all.total_size, 130, "フォルダーのサイズは合計に入らない");
    assert_eq!(
        all.rows.first().map(|r| &r.key),
        Some(&SummaryKey::Folder),
        "フォルダー行が先頭に来る"
    );

    let selected = selected_of(&kind).expect("チェックがあるので載るべき");
    assert_eq!(selected.total_count, 1);
    assert_eq!(selected.total_size, 100, "選ばれているのは c.zip だけ");
}

/// **ハイライト（＝カーソル行）は「選択」として数えない。**
///
/// このモックは実ビューと同じく、一覧を差し替えた時点でハイライトを先頭行へ置く
/// （`ItemListView::set_model` の `select_single(0)`）。矢印キーの `move_to(_, false)` も
/// `select_single` なので、ハイライトは常に 1 件立っている。これを選択として数えると
/// 「選択項目のみ」が既定でカーソル 1 行だけの表になり、この機能の主目的（今いる場所の内訳）が
/// 毎回チェックを外さないと見られなくなる（PR #1974 レビュー指摘）。
#[test]
fn file_type_summary_ignores_the_cursor_row_highlight() {
    let mut setup = TestSetup::new();
    attach_checked_items(
        &mut setup,
        vec![verify_file("a.txt", 10), verify_file("b.zip", 20)],
        // チェックはゼロ。ハイライトは `set_model` が先頭行へ置いたまま。
        &[],
    );

    let kind = FileOpsHandler::file_type_summary_modal(&setup.state, 0).expect("材料は組まれる");

    assert!(
        selected_of(&kind).is_none(),
        "チェックが 1 件も無いのに選択側が立っている（ハイライトを数えている）"
    );
}

/// `Space` で選んだ項目（チェック）が対象になる。
///
/// `Space` はチェックを付けたあとカーソルだけ次行へ進めるので、**ハイライトはチェックして
/// いない行に残る**。ハイライトを数える実装では、選んだ 2 件が 1 件も入らない。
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
        .expect("チェックがあるので載るべき");

    assert_eq!(selected.total_count, 2);
    assert_eq!(selected.total_size, 30, "チェックした 2 件だけを数える");
}

/// 数えるものが無ければ材料を組まない（＝開かずにトーストで返す）。空の表を出すと、
/// 閉じるだけの操作になる。
#[test]
fn file_type_summary_opens_nothing_for_an_empty_listing() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![], &[]);

    assert!(FileOpsHandler::file_type_summary_modal(&setup.state, 0).is_none());
}

/// `..` しか無い一覧も「数えるものが無い」側（`..` は件数にもサイズにも入らない）。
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
        "`..` だけの一覧で表を出しても数字は全部 0 になる"
    );
}

/// メニュー / パレットの id がこの入口へ届き、消費される（#1183 の「押しても無反応」除け）。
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

    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
}

/// 一覧エクスポート（#1366）の投函材料から、対象の行と素性を取り出す。
fn export_request_of(
    kind: ModalDialogKind,
) -> crate::presentation::windows::window_state::list_export_controller::ExportRequest {
    match kind {
        ModalDialogKind::ExportList { request } => *request,
        _ => panic!("ExportList 以外が組まれた"),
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

/// **チェックが無ければ表示中の全行を書き出す。ハイライト（＝カーソル行）は選択に数えない。**
///
/// モックは実ビューと同じく、一覧を差し替えた時点でハイライトを先頭行へ置く。ハイライトを
/// 見る実装では、何も選ばずに押したときの既定がカーソル 1 行だけのファイルになる（#1467 と
/// 同じ罠）。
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
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
    );

    assert_eq!(export_names(&request), vec!["sub", "a.txt", "b.txt"]);
    assert!(
        !request.dialog.from_checked,
        "全行はチェック由来と名乗らない"
    );
    assert_eq!(request.dialog.item_count, 3);
}

/// チェックがあれば、チェックした行だけを表示順で書き出す。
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
        // 付けた順ではなく表示順で並ぶこと。
        &[2, 0],
    );

    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
    );

    assert_eq!(export_names(&request), vec!["a.txt", "c.txt"]);
    assert!(request.dialog.from_checked);
}

/// `..` はどちらの取り方でも書き出さない。`..` だけの一覧は「書き出すものが無い」側。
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
        "`..` だけでは書き出すものが無い"
    );

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![parent, verify_file("a.txt", 1)], &[]);
    let request = export_request_of(
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
    );
    assert_eq!(export_names(&request), vec!["a.txt"]);
}

/// 空の一覧では材料を組まない（＝開かずにトーストで返す）。
#[test]
fn export_list_opens_nothing_for_an_empty_listing() {
    use crate::presentation::windows::window_state::ListExportController;

    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![], &[]);

    assert!(ListExportController::export_modal(&mut setup.state, 0).is_none());
}

/// 通常の一覧では、フォルダーにだけ降りる手段（ペインの FS とその項目のパス）が付き、
/// パス列は項目の実パスになる。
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
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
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
        "フォルダーには降りる手段が付くべき"
    );
    assert!(request.targets[1].source.is_none(), "ファイルには付けない");
    assert_eq!(
        crate::presentation::windows::window_state::list_export_controller::display_path(
            &dir.location,
            &dir.item,
        ),
        r"C:\test_dir\sub",
        "パス列はクリップボードへのパスのコピーと同じ実パス"
    );
}

/// 配送先: オプションを閉じたら保存先の選択へ進まず、何も投入しない。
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
        "オプションダイアログは開くべき"
    );
    assert!(
        dialogs.export_path_calls.lock().unwrap().is_empty(),
        "閉じたのに保存先を尋ねてはならない"
    );
    assert!(setup.state.ui.pending_export_list.is_empty());
}

/// 配送先: 保存先の選択を閉じたら投入しない。保存先は選んだ形式で尋ねる。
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
        "保存先は選んだ形式で尋ねるべき"
    );
    assert!(setup.state.ui.pending_export_list.is_empty());
}

/// 配送先: 両方を確定すると、押した時点の対象で書き出しが投入される。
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
    assert_eq!(calls[0].item_count, 1, "チェックした 1 件だけが対象");
    assert_eq!(
        setup.state.ui.pending_export_list.len(),
        1,
        "完了で引く受け皿が控えられるべき"
    );
    notifier.wait_for_completion(crate::application::job_manager::file_op::EXPORT_LIST);
    let text = std::fs::read_to_string(&dest).expect("書き出されているはず");
    assert!(
        text.contains("b.txt") && !text.contains("a.txt"),
        "{text:?}"
    );
}

/// フォルダーが無い対象では `has_dirs` が倒れる（ダイアログは再帰を選べなくする）。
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
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
    );

    assert!(!request.dialog.has_dirs);
}

/// メニュー / パレットの id がこの入口へ届き、消費される。
#[test]
fn export_list_is_reached_from_the_command_id() {
    let mut setup = TestSetup::new();
    attach_checked_items(&mut setup, vec![verify_file("a.txt", 10)], &[]);
    let window = HWND(std::ptr::null_mut());

    let res = FileOpsHandler::handle(window, &mut setup.state, menu::IDM_TOOLS_EXPORT_LIST as u32);

    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
}

/// 確定した設定で投入すると、ジョブが走って書き出し先にファイルができ、完了で引く受け皿が
/// 控えられる。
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
        ListExportController::export_modal(&mut setup.state, 0).expect("材料は組まれる"),
    );
    let dir = tempfile::tempdir().expect("temp dir");
    let dest = dir.path().join("out.csv");
    let options = ExportOptions {
        bom: false,
        columns: vec![ExportColumn::Name, ExportColumn::Size],
        ..ExportOptions::default()
    };

    let id = ListExportController::submit(&mut setup.state, request, options, dest.clone())
        .expect("投入されるべき");
    assert!(
        setup.state.ui.pending_export_list.contains_key(&id),
        "完了で引く受け皿が控えられるべき"
    );
    notifier.wait_for_completion(crate::application::job_manager::file_op::EXPORT_LIST);

    let text = std::fs::read_to_string(&dest).expect("書き出されているはず");
    let rows: Vec<&str> = text.split("\r\n").skip(1).collect();
    assert_eq!(rows, vec!["a.txt,10", "b.txt,20", ""]);
}

/// id ディスパッチからジョブが実際に走り、重複が集まる。
#[test]
fn find_duplicates_runs_the_scan_and_collects_groups() {
    let mut setup = TestSetup::new();
    // 走査の起点はペインの現在フォルダー。項目のパスをそこへ合わせないと列挙が空になり、
    // 「重複が出ない」のか「起点が違う」のか区別が付かなくなる。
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
        .expect("走査ジョブの待ち情報が登録されるべき")
        .collected
        .clone();
    notifier.wait_for_completion(crate::application::job_manager::file_op::FIND_DUPLICATES);

    let scan = collected.lock().unwrap().clone();
    assert_eq!(scan.groups.len(), 1, "内容一致の組が出るべき: {scan:?}");
    assert_eq!(
        scan.groups[0]
            .files
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["a.bin", "b.bin"]
    );
}

/// 走査が終わったら結果ダイアログへ、集めたものがそのまま渡る。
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

/// 重複ゼロで**読めなかったものも無い**ならダイアログを出さない（閉じるだけの空の表になる）。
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
        "重複が無いのにダイアログを開いてはならない"
    );
}

/// **読めなかったものがあれば、重複ゼロでもダイアログを出す。**
///
/// その分だけ走査は不完全で「見つかりませんでした」では誤解させる（#940 / #643 と同じ判断）。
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
        "読めなかった枝があることを伝える必要がある"
    );
}

/// 選ばれたファイルが既存の削除経路へ渡り、**走査したときの FS**に対して消える。
///
/// アクティブペインから FS を引き直すと、走査中にペインが別の場所（別 FS）へ移っていた場合に
/// そちらへ削除を出してしまう。ここでは走査時の FS をペインとは別のインスタンスにして、
/// 引き直していないことを確かめる。
#[test]
fn duplicate_scan_deletes_through_the_scanned_file_system() {
    let mut setup = TestSetup::new();
    let dialogs = setup.attach_dialog_service();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    // 走査に使った FS。ペインの現在 FS（`setup.fs`）とは別インスタンス。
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
        "削除は確認ダイアログを通すべき（この画面で作り直さない）"
    );
    assert!(
        scanned_fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(paths) if paths == &vec![std::path::PathBuf::from(r"C:\test_dir\b.bin")]
        )),
        "走査した FS に対して削除すべき: {:?}",
        scanned_fs.get_calls()
    );
    assert!(
        !setup
            .fs
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "アクティブペインの FS から引き直してはならない: {:?}",
        setup.fs.get_calls()
    );
}

/// ダイアログを閉じただけなら何も消さない。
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
        "閉じただけで削除の確認へ進んではならない"
    );
}

// ---- `..`（ParentDir）を操作対象にしない（#1274） ----
//
// 除外そのものは `Pane::get_selected_file_items` の単体テストが押さえる。ここでは「コマンド id
// → ハンドラー → ダイアログ」の実経路で `..` が落ちていることを見る。#1274 は**入口ごとに
// ガードを置いていたために圧縮と改名ダイアログで漏れた**不具合なので、漏れていた 2 つを
// コマンド id から確かめる。

/// アクティブペインへ一覧を据え、`focused` をフォーカス行にする（チェックはしない）。
///
/// フォルダーを開いた直後そのもの。チェック 0 件のときフォーカス行へフォールバックする規則が
/// あるため、`..` にカーソルがあるだけでファイル操作の対象になり得る。
/// 戻り値はビューの呼び出しログ。`set_focus`（＝`restore_focus` が通ったか）の観測に使う。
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

/// `..` の `FileItem`。実装（`local_filesystem/query.rs` の合成）と同じく **path は親フォルダー
/// 自身**にする——ここを `..` という相対パスにすると、落とし損ねても無害に見えてしまう。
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

/// `..` にカーソルがあるだけなら圧縮ダイアログを開かない（#1274 の本体）。
///
/// 通っていた頃は既定名が `...zip` になり、そのまま実行すると**親フォルダー配下がまるごと**
/// 書庫に入った。観測点をダイアログにするのは、ここが「対象を確定した」最初の地点だから。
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
    assert_eq!(res, Some(LRESULT(0)), "コマンドはここで消費されるべき");
    assert!(
        dialogs.compress_calls.lock().unwrap().is_empty(),
        "`..` に対して圧縮ダイアログを開いてはならない: {:?}",
        dialogs.compress_calls.lock().unwrap()
    );
}

/// 対照: 通常ファイルにカーソルがあれば（チェック 0 件でも）これまでどおり圧縮できる。
///
/// 除外が広すぎて「フォーカス行へのフォールバックごと殺した」場合にここが赤くなる。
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
    assert_eq!(calls.len(), 1, "圧縮ダイアログが 1 回開くべき");
    assert_eq!(calls[0].0, "a.zip", "既定名は選択ファイルの stem から作る");
}

/// `..` にカーソルがあるだけなら、クリップボードとショートカット作成は**黙って no-op**（#1274 レビュー）。
///
/// 中央フィルターで対象が空になるのは `..` にカーソルがあるだけの**常態**なので、そのまま
/// capability 判定へ落とすと「ローカル限定」「コピー非対応」という**誤った理由**の警告が
/// ローカルフォルダーで出る。トースト自体はテストから観測できない（`ToastManager` は実 Win32 で
/// テストでは `None`）ため、誤警告の枝ではなく no-op + フォーカス復元の枝を通ったことを
/// 一覧の `set_focus` で見る（警告の枝はフォーカスを戻さずに `return` する）。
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
            "id={id}: `..` では no-op + フォーカス復元で戻るべき（誤った理由の警告へ落ちている）"
        );
    }
}

/// `..` にカーソルがあるだけなら改名ダイアログを開かない（#1274 の棚卸しで見つかった 2 件目）。
///
/// `F2` のインライン経路（`start_inline_rename_at`）だけがガードされていて、メニュー「名前の
/// 変更」（`IDM_EDIT_RENAME` → `handle_rename_path`）は素通しだった。通すと**親フォルダーの
/// 名前**を変える改名ダイアログが開く。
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
        "`..` に対して改名ダイアログを開いてはならない: {:?}",
        dialogs.rename_calls.lock().unwrap()
    );

    // 対照: 通常行にカーソルがあれば開く（`..` の除外が改名経路ごと殺していない）。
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

// ---- 即時フィルター中の「上へ」（#1442） ----
//
// `[filter] clear_on_go_up` が on のとき、フィルターが掛かっているあいだの「上へ」は移動せず
// フィルターだけを解除する。ガードは `NavigationController::navigate_go_up`（収束点）に置いて
// あるので、ここでは**入口ごと**に「2 段階になる経路」と「ならない経路」を固定する。

/// アクティブペイン（index 0）を `C:\test_dir` に置き、`..` + ファイル 1 件の一覧を据えたうえで
/// 即時フィルターを掛けた状態を作る。`/` を押して照合語を打ち、`Enter` でリストへ戻った直後
/// （Omnibar は `Filter` モードのまま・モデルは絞り込み済み）と同じ状態。
///
/// 戻り値は投入された列挙要求の受信口。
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
    .expect("テスト用フォルダーを開けるべき");
    attach_focused_item(
        &mut setup,
        vec![parent_dir_of_test_dir(), test_dir_file("a.txt")],
        1,
    );
    // 列挙ジョブの受信口は現在パスを据えたあとで繋ぐ（ここまでの列挙を観測へ混ぜない）。
    let requested_paths = setup.attach_job_manager();

    OmnibarController::activate(&mut setup.state, HWND(std::ptr::null_mut()));
    pane0_list_view(&setup).set_filter(Some("a"));
    assert!(
        pane0_list_view(&setup).filter_active(),
        "前提: 絞り込み済み"
    );

    (setup, requested_paths)
}

/// ペイン 0 の一覧ビュー。アクティブがどちらでもペイン 0 を返す（アクティブを 1 へ移した後に
/// 「元のペイン」の意味で読むテストがある）。
fn pane0_list_view(setup: &TestSetup) -> &dyn ListViewOperation {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .list_view
        .as_deref()
        .expect("一覧ビューは据えてある")
}

/// アクティブペインに列挙ジョブが載っているか（＝「上へ」が移動として走ったか）。
fn listing_in_flight(setup: &TestSetup) -> bool {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .in_flight_listing
        .is_some()
}

/// 一覧の `BackSpace`（`ILVN_BACKSPACE`）／行の活性化（`ILVN_ITEM_ACTIVATED`）を、実際の
/// `WM_NOTIFY` 経路で送る。入口の配線（どちらの `navigate_go_up*` を呼んでいるか）まで含めて
/// 見るため、コントローラーを直接叩かない。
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

/// #1442: 設定 on のとき、フィルター中の `BackSpace` は 1 回目でフィルターだけを解除し、
/// 2 回目で親フォルダーへ移動する。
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
        "1 回目はフィルターを解除すべき"
    );
    assert!(
        !OmnibarController::is_active(&setup.state),
        "フィルターモードも畳んでパス表示へ戻すべき（モードが残ると背景更新のパス上書きガードが効き続ける）"
    );
    assert!(
        !listing_in_flight(&setup),
        "1 回目は移動しない（列挙ジョブを投入しない）"
    );
    assert_eq!(
        setup.state.ui.pane_manager.panes[0].get_current_path(),
        &before,
        "1 回目で現在パスが変わってはならない"
    );

    // 2 回目で親へ移動する（解除しただけで「上へ」が効かなくなるのでは意味が無い）。
    send_list_notification(&mut setup, ILVN_BACKSPACE);
    assert!(listing_in_flight(&setup), "2 回目は列挙ジョブが載るべき");
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("親フォルダーへの列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442 の対照: 設定 off（既定）なら、フィルター中でも `BackSpace` 1 回で親へ移動する。
#[test]
fn backspace_goes_up_immediately_when_the_option_is_off() {
    use crate::presentation::itemviews::item_list_view::ILVN_BACKSPACE;

    let (mut setup, requested_paths) = setup_filtered_pane(false);

    send_list_notification(&mut setup, ILVN_BACKSPACE);

    assert!(listing_in_flight(&setup), "既定では 1 回で移動すべき");
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("親フォルダーへの列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: コマンド（コマンドバー「↑」・パレット・メニュー）からの「上へ」も 2 段階になる。
/// キーボードだけを手当てすると、同じ「上へ」なのに入口で挙動が割れる。
#[test]
fn the_go_up_command_clears_the_filter_first_too() {
    let (mut setup, _requested_paths) = setup_filtered_pane(true);
    let window = HWND(std::ptr::null_mut());

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);

    assert!(!pane0_list_view(&setup).filter_active());
    assert!(!listing_in_flight(&setup), "1 回目は移動しない");

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);
    assert!(listing_in_flight(&setup), "2 回目は親へ移動すべき");
}

/// #1442: コマンドパレット（`:`）から実行する「上へ」は 1 回で親へ移動する。
///
/// パレットは**開いた時点で**フィルターを解除する（`activate_command` の後始末。一覧はその場で
/// 全件へ戻る）ので、コマンドを選ぶ時点で隠れている行が無い。ここで 1 段目を挟むと、画面が
/// 何も変わらないまま操作が 1 回空振りする——`go_up_is_not_swallowed_when_the_filter_mode_has_no_query`
/// と同じ穴。パレット起動前のフィルター状態を持ち回って「上へ」で消費する形にすると、この
/// テストが赤くなる。
#[test]
fn the_go_up_command_from_the_palette_moves_in_one_press() {
    use crate::presentation::windows::window_state::OmnibarController;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    let window = HWND(std::ptr::null_mut());

    OmnibarController::activate_command(&mut setup.state, window);
    assert!(
        !pane0_list_view(&setup).filter_active(),
        "前提: パレットを開いた時点でフィルターは解除されている"
    );

    ViewHandler::handle(window, &mut setup.state, menu::IDM_NAV_UP as u32);

    assert!(
        listing_in_flight(&setup),
        "隠れている行が無いのだから、パレットからの「上へ」は 1 回で移動すべき"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("親フォルダーへの列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: 「フィルターモードだが照合語が空」（`/` を押しただけ）では 1 段目を挟まない。
///
/// 判定を Omnibar のモードで行うと、**画面が何も変わらないまま「上へ」が 1 回飲まれる**。
/// 隠れている行が無いのだから解除する対象も無い。
#[test]
fn go_up_is_not_swallowed_when_the_filter_mode_has_no_query() {
    use crate::presentation::itemviews::item_list_view::ILVN_BACKSPACE;
    use crate::presentation::windows::window_state::OmnibarController;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    // 打った照合語を消した状態（モードは `Filter` のまま）。
    pane0_list_view(&setup).set_filter(None);
    assert!(
        OmnibarController::is_active(&setup.state),
        "前提: モードはフィルターのまま"
    );

    send_list_notification(&mut setup, ILVN_BACKSPACE);

    assert!(
        listing_in_flight(&setup),
        "隠れている行が無いなら即座に移動すべき"
    );
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("親フォルダーへの列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #1442: `..` 行の活性化（Enter / ダブルクリック）はフィルター中でもそのまま移動する。
///
/// 行を選んで開く操作なので 2 段階にする意味が無く、`..` は照合語に依らず常に可視なので
/// この導線は残る。ここが `navigate_go_up`（ガード付き）へ戻されると、フィルター中に `..` を
/// ダブルクリックしても何も起きない（ように見える）。
#[test]
fn activating_the_parent_dir_row_moves_even_while_filtering() {
    use crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED;

    let (mut setup, requested_paths) = setup_filtered_pane(true);
    // `..` 行へカーソルを移す。
    pane0_list_view(&setup).set_selected_item(0);

    send_list_notification(&mut setup, ILVN_ITEM_ACTIVATED);

    assert!(
        pane0_list_view(&setup).filter_active(),
        "`..` の活性化ではフィルターを解除しない"
    );
    assert!(listing_in_flight(&setup), "そのまま親へ移動すべき");
    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("親フォルダーへの列挙要求が投入されるべき");
    assert_eq!(requested, VirtualPath::from_string("C:\\"));
}

/// #2879: シェル能力の無い FS（SFTP 相当）のシンボリックリンク行は、**入口のどれから開いても**
/// ファイルとして開く前に参照先の確認を背景ジョブへ投入する。活性化（Enter / ダブルクリック）・
/// `X`（`IDM_FILE_EXECUTE`）・「開く」（`IDM_FILE_OPEN`）のどれかが `open_file_item` へ直接
/// 戻されると、その入口だけフォルダーへのリンクに「開けません」の通知が出る。
#[test]
fn every_entry_defers_a_remote_symlink_row_to_resolution() {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::itemviews::item_list_view::ILVN_ITEM_ACTIVATED;

    type Entry = fn(&mut TestSetup);
    let entries: [(&str, Entry); 3] = [
        ("活性化", |setup| {
            send_list_notification(setup, ILVN_ITEM_ACTIVATED)
        }),
        ("X", |setup| {
            let window = HWND(std::ptr::null_mut());
            FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXECUTE as u32);
        }),
        ("開く", |setup| {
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
            "{name}: シンボリックリンク行は参照先の確認を待つべき"
        );
        assert!(
            !setup
                .fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_) | CallLog::BrowserUrl(_))),
            "{name}: 確認前にファイルとして開かないべき: {:?}",
            setup.fs.get_calls()
        );
    }
}

// ===== 新しいタブで開く（#1418）=====

/// 一覧に `list_dir` をフォーカス、ツリーに `C:\tree_dir` を選択で据えた状態を作る。
/// `open-in-new-tab` の対象がどちらから採られるかを 1 回の実行で見分けられるよう、
/// **両方に別々のフォルダーを置く**。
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
    assert_eq!(tabs.len(), 2, "バックグラウンドタブが 1 枚増えるべき");
    tabs[1].navigator.get_current_path().clone()
}

/// `open-in-new-tab`（#1418）の対象は**最後にフォーカスした側**で決まる。一覧側。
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

    assert!(res.is_some(), "ハンドラーへ配線されているべき");
    assert_eq!(
        opened_tab_path(&setup),
        VirtualPath::Physical(std::path::PathBuf::from(r"C:\list_dir"))
    );
    assert_eq!(
        setup.state.ui.pane_manager.panes[0].active_tab_index(),
        0,
        "バックグラウンドで開く（表示中のタブは切り替わらない）"
    );
}

/// ツリーにフォーカスがあるときは選択ノードが対象。ここを一覧固定にすると、ツリーの
/// 右クリックメニューから実行しても一覧のカーソル行が開く（見ている行と違う場所が開く）。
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

/// フォーカス行がフォルダーでなければ何も起きない（コマンドは常に有効なので、実行が
/// 空振りする側で受ける）。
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
        "ファイル行ではタブを増やさない"
    );
}

// ===== 先頭/末尾へのカーソルジャンプ（#1390）=====

/// フォーカスに応じてリスト/ツリーへ振り分けることを確かめる。`last_focused_pane` が一覧なら
/// リストの `navigate_to_edge` だけが呼ばれ、ツリーへは何も積まれない。逆にツリーへ切り替えると
/// ツリー側だけへ積まれる。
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
        "一覧フォーカス中はツリーへ積まれない"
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
        "ツリーフォーカス中は一覧へ積まれない"
    );
}

/// `IDM_FILE_OPEN`（右クリック「開く」／コマンドパレット）も、**クラウド基底の検索結果では
/// 行の実体を開く**（#1715）。
///
/// 行き先の導出は一覧の活性化・中クリックと同じ `VirtualPath::child_for_listing_item` の
/// 1 か所へ寄せてある。ここが `current.join(&item.name)` へ戻ると、基点 `/Work` の検索で
/// `/Work/Sub/Hit` を見つけたのに `/Work/Hit` を開く（Google Drive / Box では表示名を
/// file_id として積んだ無効なパスになる）。
#[test]
fn opening_a_cloud_search_hit_navigates_to_the_row_location() {
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::domain::virtual_path::SearchQuery;
    use crate::tests::mocks::{MockFileSystem, MockListView};

    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    // ログイン済み相当（`dropbox://` の解決先が無いと FS 解決で落ちて要求が飛ばない）。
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
    assert!(res.is_some(), "ハンドラーへ配線されているべき");

    let requested = requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("フォーカス行の列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
        "検索結果の行が指す実体（サブフォルダー配下）を開くべき"
    );
    assert_ne!(
        requested,
        base.join("Hit").expect("配下を持つ場所"),
        "基点への連結（`Search::join`）に落ちている"
    );
}

// ─── 疑似ルートの合成リスティングを「開く」（#1718） ───────────────────────────

/// 疑似ルートの合成リスティング 1 種ぶんの据え付け。
///
/// 行の `path` は「現在地の子」ではなく各サービスの実体（実 URL）か、さらに下の疑似ルート。
/// 現在地との連結は先頭が疑似スキームのゴミパスになる。
struct SyntheticListingCase {
    /// 現在地。疑似ルートは `VirtualPath::Physical` のパス文字列で表される。
    current: &'static str,
    row_name: &'static str,
    row_path: &'static str,
}

/// 活性化と同じ 4 種（`pinned://` を含めて 5 例）。`drives://` は行が絶対パスなので通常の
/// 導出で通り、ここには要らない。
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
    // ピン留めしたセクションルート。ローカルの絶対パスを刺すと、分岐を落としても
    // `child_for_listing_item` の「絶対パスはそのまま」で通ってしまい、外したことに気付けない。
    SyntheticListingCase {
        current: "pinned://",
        row_name: "OneDrive",
        row_path: "onedrive-root://",
    },
];

/// 「開く」の入口。同じ行に対してどれを撃っても行き先は 1 つでなければならない。
#[derive(Clone, Copy, Debug)]
enum OpenEntry {
    /// 一覧の活性化（ダブルクリック / Enter）。
    Activated,
    /// 右クリック「開く」／コマンドパレット Open。
    FileOpen,
    /// `X`（実行）。
    Execute,
}

/// `case` の行を `entry` で開き、投入された列挙要求のパスを返す。
///
/// 未ログインのプレースホルダー行（`onedrive-personal://` 等）は使わない——ログイン確認の
/// `MessageBox` が開いてテストが復帰しなくなる。
fn open_synthetic_row(case: &SyntheticListingCase, entry: OpenEntry) -> VirtualPath {
    use crate::tests::mocks::MockListView;

    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    // ログイン済み相当（行の実体がクラウド URL のとき、解決先が無いと要求が飛ばない）。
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
            // 実際の `WM_NOTIFY` 経路で送る（入口の配線ごと見るため）。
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
                "`IDM_FILE_OPEN` がハンドラーへ配線されているべき"
            );
        }
        OpenEntry::Execute => {
            let res =
                FileOpsHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXECUTE as u32);
            assert!(
                res.is_some(),
                "`IDM_FILE_EXECUTE` がハンドラーへ配線されているべき"
            );
        }
    }

    requested_paths
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .unwrap_or_else(|_| {
            panic!(
                "{:?}: {} の行 `{}` で列挙要求が投入されるべき（現在地との連結はどの FS も \
                 引き受けられず、`UnsupportedScheme` のモーダルで止まる）",
                entry, case.current, case.row_path
            )
        })
}

/// **疑似ルートの合成リスティングでは、どの入口から開いても行の実体へ行く**（#1718）。
///
/// 行の `path` はサービスの実体そのもので、現在地との連結（`current.join(表示名)`）は
/// `onedrive-root://\OneDrive Business` のようなどこも指さないパスになる。以前は活性化だけが
/// 4 種を分岐していて、同じ行で Enter は開けるのに「開く」は
/// `このスキームには対応していません: onedrive-root://` のモーダルになっていた。
#[test]
fn every_entry_opens_the_row_location_in_a_synthetic_listing() {
    for case in SYNTHETIC_LISTINGS {
        let expected = VirtualPath::from_string(case.row_path);
        let joined = VirtualPath::Physical(std::path::PathBuf::from(case.current))
            .join(case.row_name)
            .expect("配下を持つ場所");

        let mut opened = Vec::new();
        for entry in [
            OpenEntry::Activated,
            OpenEntry::FileOpen,
            OpenEntry::Execute,
        ] {
            let requested = open_synthetic_row(case, entry);
            assert_eq!(
                requested, expected,
                "{:?}: {} の行は実体 `{}` を開くべき",
                entry, case.current, case.row_path
            );
            assert_ne!(
                requested, joined,
                "{:?}: 現在地への連結に落ちている（{}）",
                entry, case.current
            );
            opened.push((entry, requested));
        }

        // 入口ごとに分岐を書くと、ここが割れる（#1718 が踏んだ形）。
        assert!(
            opened.windows(2).all(|w| w[0].1 == w[1].1),
            "同じ行なのに入口で行き先が違う: {opened:?}"
        );
    }
}

// ---- ごみ箱へ送れない項目の扱い（#1706） ----
//
// 「ごみ箱へ移動しますか」に答えた利用者に対して、戻せない削除を巻き添えでしないこと。
// 送れない項目は**ごみ箱送りの対象から外して**残りを消し、外した分はトーストで知らせる。
// 名前の形から「送れるか」を決める規則そのものは実 FS 側の検査
// （`local_filesystem::abnormal_name_tests::can_move_to_trash_reports_the_abnormal_ones`）が
// 持っており、ここではモックに事実だけを宣言させて UI の振り分けを見る。

/// 削除の対象（`(パス, 表示名)` の並び）を組む。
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

/// 送れない項目が混ざっていても、**残りはごみ箱へ送る**。確認ダイアログに出るのも残りだけ。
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
        "確認ダイアログに出るのは実際に消す分だけ"
    );
    assert_eq!(
        *dialogs.delete_confirm_permanent.lock().unwrap(),
        Some(false),
        "選択全体を恒久削除へ倒してはいけない"
    );
    assert!(
        fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(paths) if paths == &vec![std::path::PathBuf::from(r"C:\test_dir\a.txt")]
        )),
        "送れる分だけを削除すべき: {:?}",
        fs.get_calls()
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_))),
        "恒久削除へ化けてはいけない: {:?}",
        fs.get_calls()
    );
}

/// 送れない項目しか無いなら、確認ダイアログまで進まない（消すものが 1 件も無い）。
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
        "消すものが無いなら確認しない"
    );
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItems(_) | CallLog::DeleteItemsPermanently(_)
        )),
        "何も削除しない: {:?}",
        fs.get_calls()
    );
}

/// 恒久削除（`Shift+Delete`）なら送れない項目も**外さない**。
///
/// 外す理由はごみ箱に入らないことなので、はじめからごみ箱を使わない経路では対象のまま。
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
        "恒久削除では両方が対象"
    );
    assert!(
        fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::DeleteItemsPermanently(paths) if paths.len() == 2
        )),
        "両方を恒久削除すべき: {:?}",
        fs.get_calls()
    );
}

// ─── 操作確認ポリシー（#1484） ──────────────────────────────────────────────

/// `[confirmations]` を**実ファイルへ**書く。
///
/// `WindowState::new` へ渡す `AppConfig` は起動時の復元に使われるだけで、
/// `WindowState::confirmation_policy` が読むのは `ConfigRepository`（＝ファイル）のほう。
/// ここを取り違えると、設定が届いていないのに緑になる。
fn write_confirmations(setup: &TestSetup, body: &str) {
    std::fs::write(
        setup._config_file.path(),
        format!("[confirmations]\n{body}"),
    )
    .expect("設定ファイルを書けるべき");
}

/// 削除の確認を切ると、**確認ダイアログを出さずに**消える（#1484）。
///
/// 判定は「ダイアログが `false` を返した」ではなく**呼ばれた記録が無い**ことで見る。
/// モックの既定の戻り値は `false` なので、結果だけでは「出して断られた」と区別できない。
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
        "確認を切ったのにダイアログを出した"
    );
    assert!(
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "確認を切ったら削除まで進むべき: {:?}",
        fs.get_calls()
    );
}

/// 通常削除と恒久削除の確認は**別々のトグル**（#1484）。
///
/// Files の「完全削除のみ確認する」に当たる組み合わせ（通常オフ / 恒久オン）が成立すること。
/// 1 つのフィールドを両方が読んでいると、ここで恒久削除まで無確認になる。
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
        "恒久削除の確認まで消えている"
    );
    assert_eq!(
        *dialogs.delete_confirm_permanent.lock().unwrap(),
        Some(true)
    );
}

/// 転送のテスト用に、2 ペイン・一覧・ジョブマネージャーを据える。
///
/// アクティブペイン（0）は `C:\test_dir` に `a.txt` が 1 件あり、カーソルはその行。
/// 逆ペイン（1）は `C:\other_dir`＝転送の宛先。
fn setup_for_transfer(setup: &mut TestSetup) -> Arc<MockDialogService> {
    setup_for_transfer_capturing(setup).0
}

/// [`setup_for_transfer`] に加えて完了通知の記録先も返す。ジョブが FS まで届いたこと
/// （`CallLog::CopyItems` の宛先）を `wait_for_completion` で待ってから見るのに要る。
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

/// 既定ではコピーの前に確認しない＝**現行挙動**（#1484）。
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
        "既定で確認ダイアログを出した"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "既定ではそのまま転送を投入するべき"
    );
}

/// コピーの確認を入れると出て、**断ればジョブを投入しない**（#1484）。
///
/// 本文には件数と宛先が入る——「コピーしますか」だけでは、どこへ運ぼうとしているのかが
/// 分からないまま Yes を押すことになる。
#[test]
fn turning_on_the_copy_confirmation_asks_and_a_refusal_submits_nothing() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let dialogs = setup_for_transfer(&mut setup);
    write_confirmations(&setup, "before_copy = true\n");
    // 戻り値を積まない＝モックの既定 `false`（断る）。

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.confirm_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "確認ダイアログが出ていない");
    // 期待値も `fl!` で作る（#1663）。キーを直書きすると、同じバイナリ内で `i18n::init` を
    // 呼ぶテストが先に走ったときだけ落ちる＝テスト順に依存する。
    // 対象 1 件のコピー用の文言が選ばれたことはこれで確定し、その文面に対象名と宛先が入るかは
    // カタログを直に読む `the_transfer_confirmation_names_the_items_and_the_destination` が見る。
    assert_eq!(
        calls[0].0,
        crate::fl!("confirm-transfer-copy-title"),
        "コピーの確認の見出しになっていない"
    );
    assert_eq!(
        calls[0].1,
        crate::fl!(
            "confirm-transfer-copy-one",
            name = "a.txt",
            dest = "C:\\other_dir"
        ),
        "対象 1 件のコピー用の文言になっていない"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに転送を投入した"
    );
    // **ラベルも降ろす。** `current_op_label` を消費するのは `with_job_manager_history` の
    // `take()` だけなので、断って抜けると残留し、次に投入されたラベルを持たないジョブ
    // （新規フォルダー・新規ファイル）の進捗が「コピー」と名乗る。
    assert_eq!(
        setup.state.ui.current_op_label, None,
        "断ったのに操作ラベルが残っている"
    );
}

/// 転送の確認は**対象と宛先を名乗る**（#1484）。
///
/// 「コピーしますか」だけでは、どこへ運ぼうとしているのかが分からないまま Yes を押すことに
/// なる。i18n を初期化せずカタログを直に読む（#1384 / #1663）ので、ja / en の**両方**を測る
/// ——片方だけ引数を落とすと、その言語でだけ宛先が消える。
#[test]
fn the_transfer_confirmation_names_the_items_and_the_destination() {
    let catalogs = [
        ("ja", include_str!("../../../assets/i18n/ja/nextfiler.ftl")),
        ("en", include_str!("../../../assets/i18n/en/nextfiler.ftl")),
    ];
    // (キー, 本文に必ず現れる変数)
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
                .unwrap_or_else(|| panic!("{lang} に {key} が無い"));
            for var in vars {
                assert!(
                    line.contains(var),
                    "{lang} の {key} に {var} が無い: {line}"
                );
            }
        }
    }
}

/// コピーの確認を入れても、**移動のトグルは別**（#1484）。
///
/// 1 つのフィールドを両方が読んでいると、「コピーだけ確認する」設定が移動まで止める。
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
        "移動なのにコピーのトグルで止まった"
    );
    assert!(setup.state.ui.processing_tasks_count > 0);
}

// ─── 保持フィルターのマスク付き転送（#2229） ──────────────────────────────

/// 保持フィルターのマスク付き転送は、確認設定（`before_copy`）を入れていなくても常に確認し、
/// 本文にマスクの注記を足す。承諾すれば投入する（引き上げ #1439 と同じ作法）。
///
/// 落ちる条件: マスク付きでも既定のまま確認をスキップする、または本文にマスクの注記が無い。
#[test]
fn masked_transfer_always_confirms_and_names_the_mask() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    // `config_repository` は `TestSetup::with_config` に渡した `AppConfig` とは別の
    // （テンプディレクトリ上の実ファイルを読む）ストアなので、読み出す側を差すには
    // `write_confirmations` と同じくファイルへ書く（#1420 の注記どおり）。
    std::fs::write(
        setup._config_file.path(),
        "[filter]\nheld_scopes_operations = true\n",
    )
    .expect("設定ファイルを書けるべき");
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
        "既定の確認設定オフでも、マスク付き転送は確認するべき: {calls:?}"
    );
    let mask_note = crate::fl!("confirm-transfer-mask-note", mask = "*.txt");
    assert!(
        calls[0].1.contains(&mask_note),
        "本文にマスクの注記が無い: {}",
        calls[0].1
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "承諾したのに転送を投入していない"
    );
}

/// マスク付き転送が自分自身の配下フォルダーへ向かうと、確認へ進む前に断り、投入もしない
/// （#2229）。マスクなしならシェル/FS 側が「宛先が出所のサブフォルダー」を拒否するが、
/// マスク付きはフォルダーを作らずファイルへ分解して運ぶため、その保護が働かず
/// `sub\sub\…` のような入れ子を黙って作ってしまう。
///
/// 落ちる条件: 確認へ進む、または投入してしまう。
#[test]
fn masked_transfer_into_its_own_subfolder_is_refused() {
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    let mut setup = TestSetup::new();
    std::fs::write(
        setup._config_file.path(),
        "[filter]\nheld_scopes_operations = true\n",
    )
    .expect("設定ファイルを書けるべき");
    // 逆ペインを、マスク付きで選ぶフォルダー（`sub`）自身の配下へ寄せる。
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
        "自分自身の配下への転送は確認へ進まないべき"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "自分自身の配下への転送は投入されないべき"
    );
}

/// 条件付きコピー（#1451）は、直接選んだファイルが 1 件も条件に一致しなければ、確認へ
/// 進まず投入もしない（選択は空でないので、黙って戻らず理由を知らせる）。
///
/// 落ちる条件: 条件から外れた選択で確認へ進む、または投入してしまう。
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
        "一致しない選択で確認へ進まないべき"
    );
    assert_eq!(setup.state.ui.processing_tasks_count, 0, "投入しないべき");
}

/// 条件付きコピー（#1451）は、絞れる条件が 1 つも残らない登録（`content:` だけ等）を断る
/// ——そのまま運ぶと「絞ったつもりで全部運ぶ」になる。
///
/// 落ちる条件: 条件なしのまま確認へ進む、または投入してしまう。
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
            "{query:?} で確認へ進まないべき"
        );
        assert_eq!(
            setup.state.ui.processing_tasks_count, 0,
            "{query:?} で投入しないべき"
        );
    }
}

/// 条件付きコピー（#1451）でフォルダーを選ぶと、保持フィルターと同じくマスク付きの転送として
/// 常に確認し、本文に条件を示す。承諾すれば投入する。
///
/// 落ちる条件: 確認をスキップする、本文に条件が無い、または承諾しても投入しない。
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
    assert_eq!(calls.len(), 1, "マスク付き転送は確認するべき: {calls:?}");
    let mask_note = crate::fl!("confirm-transfer-mask-note", mask = "*.jpg");
    assert!(
        calls[0].1.contains(&mask_note),
        "本文に条件の注記が無い: {}",
        calls[0].1
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "承諾したのに転送を投入していない"
    );
}

// ---- 条件付き削除（#2240） ----

/// 条件付き削除は、絞れる条件が 1 つも残らない登録を断り、走査ジョブを投入しない
/// （`handle_transfer_filtered` と共有する規則, #1451）。
///
/// 落ちる条件: 走査ジョブが投入される、または `pending_filtered_delete` に載る。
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
            "{query:?} で確認へ進まないべき"
        );
        assert_eq!(
            setup.state.ui.processing_tasks_count, 0,
            "{query:?} で走査を投入しないべき"
        );
        assert!(
            setup.state.ui.pending_filtered_delete.is_empty(),
            "{query:?} で走査待ちが登録されないべき"
        );
    }
}

/// 選択が空なら黙って戻る（`handle_transfer_filtered` と同じ規則）。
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

/// ルート（ドライブ等）を選んでいると、走査すら投入せずに断る（削除と同じ門番）。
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
        "ルートは削除できない旨を知らせるべき: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    assert!(setup.state.ui.pending_filtered_delete.is_empty());
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// ごみ箱の一覧の選択は条件付き削除の対象にならない（通常削除へは倒れず、使えない旨を知らせる）。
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
        "ごみ箱では使えない旨を知らせるべき: {:?}",
        dialogs.error_calls.lock().unwrap()
    );
    assert!(setup.state.ui.pending_filtered_delete.is_empty());
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// フォルダーを選んで条件付き削除を呼ぶと、確認前の走査ジョブが 1 件投入され、登録名と条件が
/// 待ち情報に載る。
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
        "走査ジョブの待ち情報が 1 件登録されるべき"
    );
    let pending = setup
        .state
        .ui
        .pending_filtered_delete
        .values()
        .next()
        .expect("登録されるべき");
    assert_eq!(pending.query, "*.log");
    assert_eq!(pending.filter_name, "掃除");
}

/// 条件付き削除（#2240）で直接選んだファイルは、一覧が載せた所在（再帰検索の
/// `relative_dir`）を `rel_dir` に連れていく——確認画面は `rel_dir\name` を並べるので、
/// 別フォルダーにある同名ファイルを見分けられる（PR#2242 レビュー P2）。
///
/// 落ちる条件: 転送元の解決を `Flat` のまま呼び、所在が落ちる。
#[test]
fn filtered_delete_keeps_the_location_of_directly_selected_files() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::RelativeLocation;
    use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

    // 再帰検索の一覧のように、別フォルダーの同名ファイルが所在付きで並んでいる。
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
        .expect("走査が投入されるべき");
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
        "直接選んだファイルも一覧の所在を連れていくべき（確認画面で同名を見分けるため）"
    );
}

/// 直接選んだ非一致ファイルは走査の対象に含めず、フォルダーはマスク付きで展開される
/// （収集規則は条件付きコピー / 移動, #1451 と同じ）。
///
/// 落ちる条件: 走査結果 (`collected.files`) に `a.txt` が残る、またはフォルダー配下の
/// 一致ファイルが出てこない。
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
        .expect("走査が投入されるべき");
    notifier.wait_for_completion(file_op::COLLECT_FILTERED_DELETE);

    let pending = &setup.state.ui.pending_filtered_delete[&job_id];
    let scan = pending
        .collected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    assert!(
        !scan.files.iter().any(|s| s.name == "a.txt"),
        "直接選んだ非一致ファイルは対象に含めないべき: {:?}",
        scan.files.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    assert!(
        scan.files
            .iter()
            .any(|s| s.name == "x.log" && s.rel_dir == vec!["sub".to_string()]),
        "フォルダー配下の一致ファイルが出てこない: {:?}",
        scan.files
            .iter()
            .map(|s| (&s.name, &s.rel_dir))
            .collect::<Vec<_>>()
    );
    assert!(
        !scan.files.iter().any(|s| s.name == "y.txt"),
        "フォルダー配下の非一致ファイルは対象に含めないべき"
    );
}

/// 走査結果が空なら、削除確認の設定に関わらずダイアログを出さない。トーストで知らせるだけ。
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
        "対象 0 件で確認を出してはならない"
    );
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// 削除確認の設定をオフにしていても、条件付き削除は必ず確認する（設計）。本文には対象件数と
/// 条件名が入る。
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
        .expect("設定に関わらず確認するべき（summary が載るべき）");
    let expected = crate::fl!(
        "confirmation-delete-filtered",
        name = "cond",
        query = "*.log",
        count = 2usize,
        skipped = 0usize
    );
    assert_eq!(summary, expected, "本文に条件名・件数が入るべき");
}

/// 承諾すれば、走査で得たファイルだけを削除ジョブへ渡し、Undo の ForwardDelete 文脈も
/// 同じ対象で組む。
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
        "走査で得たファイルだけを削除すべき: {:?}",
        setup.fs.get_calls()
    );

    // `notifier` は完了を観測するだけで `handle_file_op_complete`（Undo スタックへの確定）を
    // 駆動しない（`CapturingFileOperationNotifier` は捕捉専用）。投入時に登録する
    // `ForwardDelete` 文脈（`state.ui.undo.pending`）を見れば、確定前でも「何を Undo の対象に
    // 登録したか」を検査できる。
    use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
    let pending_ctx = setup
        .state
        .ui
        .undo
        .pending
        .values()
        .next()
        .expect("ForwardDelete 文脈が登録されるべき");
    match pending_ctx {
        JobHistoryContext::ForwardDelete(pd) => {
            let mut got = pd.paths.clone();
            let mut want = expected_paths.clone();
            got.sort();
            want.sort();
            assert_eq!(got, want, "Undo の対象は走査結果と一致するべき");
        }
        _ => panic!("ForwardDelete 文脈であるべき"),
    }
}

/// 保持フィルターを操作にも適用するかの設定トグル（#2229）。押すたびに反転し、
/// config へ保存される（次に読んだ `AppConfig` に反映される）。
///
/// 落ちる条件: 反転しない、または保存されない（読み直しても変わらない）。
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
        "既定はオフであるべき"
    );

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_FILTER_HOLD_SCOPE as u32);
    assert!(res.is_some(), "ハンドラーへ配線されているべき");
    assert!(
        setup
            .state
            .services
            .config_repository
            .as_ref()
            .unwrap()
            .load()
            .held_filter_scopes_operations(),
        "1 回目でオンへ反転し、保存されているべき"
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
        "2 回目でオフへ戻るべき"
    );
}

/// チェック表示（`checked`）は設定の現在値と連動する（#2229）。
#[test]
fn held_filter_scope_menu_checkmark_follows_the_setting() {
    use crate::presentation::windows::window_state::StatusUiController;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let ctx = StatusUiController::menu_command_context(&setup.state);
    let cmd = crate::presentation::command_registry::by_id(menu::IDM_FILTER_HOLD_SCOPE)
        .expect("レジストリに登録済みであるべき");
    assert!(
        !(cmd.checked.expect("checked 述語を持つべき"))(&ctx),
        "既定オフではチェックが付かないべき"
    );

    ViewHandler::handle(window, &mut setup.state, menu::IDM_FILTER_HOLD_SCOPE as u32);
    let ctx = StatusUiController::menu_command_context(&setup.state);
    assert!((cmd.checked.unwrap())(&ctx), "トグル後はチェックが付くべき");
}

// ─── 宛先の確認ダイアログ（#1403） ────────────────────────────────────────

/// 2 ペインの `C` は、既定では宛先を尋ねずに逆ペインへ即投入する＝**現行挙動**（#1403）。
///
/// `a_copy_does_not_ask_by_default` が見るのは「はい / いいえ」の確認で、こちらは入力
/// ダイアログ。設定を触っていない利用者の `C` が毎回ダイアログで止まらないことを固定する。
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
        "既定で宛先入力ダイアログを出した: {:?}",
        dialogs.transfer_dest_calls.lock().unwrap()
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "既定では逆ペインへそのまま投入するべき"
    );
}

/// 宛先の確認をオンにすると 2 ペインでも入力ダイアログが出て、**初期値は逆ペインの現在
/// フォルダー**（#1403）。そのまま Enter（＝初期値をそのまま返す）なら即投入と同じ宛先へ
/// 運ばれる。
///
/// 初期値を見るのは、ここが「Enter 一発で現行と同じ」の根拠だから——1 ペインと同じ
/// 「自分の現在フォルダー」を初期値にしてしまうと、Enter で自分自身へのコピー（冗長転送）に
/// 化けて何も起きない。
#[test]
fn a_two_pane_copy_asks_for_the_destination_when_opted_in() {
    use crate::application::job_manager::file_op;
    use crate::domain::file_system::TransferPlacement;
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    write_confirmations(&setup, "ask_transfer_destination = true\n");
    // 利用者は書き換えずに Enter を押す（衝突時コンボも初期値のまま）。
    dialogs.push_transfer_dest_result(Some(("C:\\other_dir".to_string(), None)));

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
    });

    let calls = dialogs.transfer_dest_calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "宛先入力ダイアログが 1 回出るべき: {calls:?}"
    );
    assert_eq!(calls[0].0, crate::fl!("toolbar-copy"), "表題はコピー");
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "初期値は逆ペインの現在フォルダーであるべき"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "Enter で確定したのに転送を投入していない"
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
        .expect("コピーが FS へ届くべき");
    assert_eq!(dest, std::path::PathBuf::from("C:\\other_dir"));
}

/// 登録フォルダー `C:\p` に別名 `proj` を付ける（#2706 の宛先ダイアログのテスト用）。
fn register_proj_alias(setup: &TestSetup) {
    let folders = &setup.state.services.registered_folder_manager;
    folders.add("C:\\p".to_string());
    folders
        .set_alias(0, Some("proj".to_string()))
        .expect("proj は別名にできる綴り");
}

/// コピーの宛先にフォルダーエイリアスを打つと、**展開した場所へ**運ぶ（#2706）。展開しなければ
/// `/proj\sub` はルート相対の `\proj\sub` として FS へ届く。前後の空白は展開にだけ落とす。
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
        "展開できる宛先なのに転送を投入していない: {:?}",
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
        .expect("コピーが FS へ届くべき");
    assert_eq!(dest, std::path::PathBuf::from("C:\\p\\sub"));
}

/// 一致しないエイリアスの形（`/nosuch`）は**投入せずに知らせる**（#2706）。移動先（Goto）は
/// ルート相対へ落とすが、宛先では転送ジョブが無い宛先を親ごと作るので、カレントドライブの
/// ルートに `nosuch` が黙って作られる。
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
        "一致しないエイリアスの宛先へ転送を投入した"
    );
    let errors = dialogs.error_calls.lock().unwrap().clone();
    assert!(
        errors.iter().any(|(_, message)| message.contains("nosuch")),
        "エイリアス名を添えて知らせるべき: {errors:?}"
    );
}

/// リンク作成の宛先もエイリアスを展開する（#2706）。4 入口のうちコピー / 移動と別の確定経路。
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
        .expect("リンク作成が FS へ届くべき");
    assert_eq!(dir, std::path::PathBuf::from("C:\\p"));
}

/// 書庫の中から取り出す先（部分展開, `open_partial_extract`）もエイリアスを展開する（#2706）。
/// 4 入口のうち最後の確定経路で、展開しなければ `\proj\out` へ書く。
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
        "展開できる宛先なのに取り出しを投入していない: {:?}",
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
        .expect("取り出しがコピーとして FS へ届くべき");
    assert_eq!(dest, std::path::PathBuf::from("C:\\p\\out"));
}

// ---------------------------------------------------------------------------------------------
// リンク作成（#1342）
// ---------------------------------------------------------------------------------------------

/// リンク作成は**常に**宛先入力ダイアログを開き、初期値は反対ペインの現在フォルダー、
/// 種類の初期値はシンボリックリンク（#1342）。
///
/// コピー（#1403）と違って `ask_transfer_destination` が既定のオフでも開くこと——種類を選ぶ
/// 行があるので、訊かずに投入する経路は無い。初期値が反対ペインなのはコピーと同じ理由
/// （Enter 一発で「向こうへ作る」になる）。
#[test]
fn create_link_opens_the_dialog_with_the_other_pane_as_destination() {
    use crate::application::job_manager::file_op;
    use crate::domain::link::{LinkKind, LinkMode};
    use crate::presentation::windows::window_state::FileOperationController;

    crate::tests::i18n::init_i18n();
    let mut setup = TestSetup::new();
    let (dialogs, notifier) = setup_for_transfer_capturing(&mut setup);
    // 利用者は宛先を書き換えず、種類だけ「ハードリンク / ジャンクション」へ変えて Enter。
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
        "宛先入力ダイアログが 1 回出るべき: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("cmd-create-link"),
        "表題はリンクの作成"
    );
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "初期値は反対ペインの現在フォルダーであるべき"
    );
    assert_eq!(
        calls[0].2,
        LinkMode::Symbolic { relative: false },
        "種類の初期値はシンボリックリンク（絶対）"
    );
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "Enter で確定したのにリンク作成を投入していない"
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
        .expect("リンク作成が FS へ届くべき");
    assert_eq!(
        created,
        (
            std::path::PathBuf::from("C:\\other_dir"),
            "a.txt".to_string(),
            std::path::PathBuf::from("C:\\test_dir\\a.txt"),
            LinkKind::Hard,
        ),
        "宛先は入力値・名前は出所の名前・種別はダイアログの選択（ファイルなのでハードリンク）"
    );
}

/// 宛先を書き換えて確定すると**書いた場所へ**作る（コピーの #1403 と同じ本題）。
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
        .expect("リンク作成が FS へ届くべき");
    assert_eq!(
        created,
        (
            std::path::PathBuf::from("C:\\elsewhere"),
            LinkKind::Symbolic { relative: true }
        ),
        "書き換えた宛先と、相対チェック込みの種別が FS まで届くべき"
    );
}

/// ダイアログを閉じれば何も投入しない。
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
        "キャンセルしたのに投入されている"
    );
    assert!(
        !setup
            .fs
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CreateLink(..))),
        "キャンセルしたのに FS へ届いている"
    );
}

/// 出所がローカルの実体パスでなければ、**ダイアログを開く前に**断る（#1342）。
///
/// クラウドの合成パス（`gdrive://…`）は Windows では `is_absolute()` が偽で、OS のリンクの
/// 参照先にできない。ダイアログを開いてから断ると、宛先を打ち終えた後で「作れない」と
/// 言われることになる。トースト自体はテストから観測できない（`ToastManager` はテストでは
/// `None`）ので、ダイアログが開いていないことと、投入が無いことで測る。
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
        "非ローカルの出所でダイアログを開いてはならない"
    );
    assert_eq!(setup.state.ui.processing_tasks_count, 0);
}

/// 宛先を書き換えて確定すると、**書いた場所へ**運ばれる（#1403 の本題）。
///
/// 逆ペインの現在フォルダー（`C:\other_dir`）ではなく、入力した `C:\elsewhere` が FS へ
/// 届く宛先になること。初期値を採ったペインの現在フォルダーへ倒れていると、書き換えが
/// 黙って無視される。移動でも同じ経路なので、こちらは `is_move` で測る。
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
        "宛先入力ダイアログが出ていない"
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
        .expect("移動が FS へ届くべき");
    assert_eq!(srcs, vec![std::path::PathBuf::from("C:\\test_dir\\a.txt")]);
    assert_eq!(
        dest,
        std::path::PathBuf::from("C:\\elsewhere"),
        "入力した宛先ではなく逆ペインへ運んだ"
    );
}

/// 投函から配送までの間に宛先ペインが消えていたら、**開かずに何もしない**（PR #2059 レビュー）。
///
/// `ShowModalDialog` はキューの末尾へ投函されるので、`C` の直後に打った `2`（1 ペイン化）が
/// 先に処理されうる。そのとき配送側が添字 1 のペインを直に引くと範囲外で落ち、別のペインで
/// 代用すると押したときと違う場所へ投入する。どちらも起こさず、静かに戻ることを固定する。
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
        // 投函（配送はクロージャを抜けてから）。
        FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat);
        // 配送より先に 1 ペインへ戻る＝宛先ペイン（添字 1）が消える。
        PaneLifecycleController::set_dual_mode(s, false, w);
        assert_eq!(s.ui.pane_manager.panes.len(), 1);
    });

    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "消えたペインを宛先にしたまま入力ダイアログを開いた: {:?}",
        dialogs.transfer_dest_calls.lock().unwrap()
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "押したときの文脈が無いのに転送を投入した"
    );
}

/// 宛先入力ダイアログをキャンセルすると、**何も投入しない**（#1403）。
///
/// 即投入の経路と違って、ダイアログの後には転送を組む処理が続く。キャンセルがそこへ
/// 流れ込むと、逆ペインへの転送が「断ったのに」起きる。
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
        "宛先入力ダイアログが出ていない"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "キャンセルしたのに転送を投入した"
    );
    assert!(
        setup
            .fs
            .get_calls()
            .iter()
            .all(|c| !matches!(c, CallLog::CopyItems(..) | CallLog::MoveItems(..))),
        "キャンセルしたのに FS へ転送が届いた: {:?}",
        setup.fs.get_calls()
    );
}

// ─── 転送ごとの衝突方針（#2017） ────────────────────────────────────────────

/// `[confirmations]` と `[file_operations]` を同時に書く（[`write_confirmations`] の 2 節版）。
///
/// 無人モードは `WindowState::new` の `AppConfig` ではなく、投入直前に `ConfigRepository`
/// から解かれる（`transfer_policy`）ので、こちらもファイルへ書く。
fn write_confirmations_and_unattended(setup: &TestSetup, confirmations: &str, unattended: &str) {
    std::fs::write(
        setup._config_file.path(),
        format!(
            "[confirmations]\n{confirmations}\n[file_operations]\nunattended = \"{unattended}\"\n"
        ),
    )
    .expect("設定ファイルを書けるべき");
}

/// 宛先入力ダイアログで選んだ衝突方針が、**そのままジョブのリゾルバへ届く**（#2017 の本題）。
///
/// 設定は「確認する」のまま、ダイアログだけで「新しい方を残す」を選ぶ。届く先は FS が
/// 受け取る `ConflictResolver::unattended()`——設定の値でもダイアログの選択でもジョブへ届く
/// 形はこの 1 つなので、どちらが勝ったかはここで測る。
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
        "転送を投入していない"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[Some(UnattendedPolicy::KeepNewer)],
        "ダイアログで選んだ方針が FS へ届いていない"
    );
}

/// ダイアログで「確認する」を選べば、**設定の無人モードをその転送だけ外せる**（#2017）。
///
/// 上書きの向きが片方しか効いていない——`Some` だけ上書きして `None` は設定へ倒す——形を
/// 作れてしまうので、逆向きも測る。移動でも同じ経路なので `is_move` で。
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
        "転送を投入していない"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[None],
        "「確認する」を選んだのに設定の無人モードが届いた"
    );
}

/// コンボの初期値は設定 `[file_operations] unattended` の現在値（#2017）。
///
/// 初期値が設定から来ていないと、無人モードを使う利用者は Enter 一発で現行と違う結果
/// （常に「確認する」）を受け取る。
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
        "宛先入力ダイアログが 1 回出るべき: {calls:?}"
    );
    assert_eq!(
        calls[0].2,
        Some(UnattendedPolicy::KeepBoth),
        "コンボの初期値が設定の無人モードでない"
    );
}

/// 宛先入力の検証行は、コピーでは「コピー後」（初期値は設定 `verify_after_copy`）、移動では
/// 「出所を消す前」（初期値は設定 `verify_after_move`）として出る（#1387 / #2621）。
///
/// 落ちる条件: 設定の値が初期値へ届かない、向きと行の種類が食い違う、コピーと移動の設定が
/// 混ざる（ここでは両方を立てず、向きごとに片方だけ立てて判別する）。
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
        // 反対側のキーだけ立てても、その向きの初期値は偽のまま。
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
        .expect("設定ファイルを書けるべき");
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

/// 宛先入力の検証の**答え**が、その 1 回の転送の方針になる（#1387 / #2621）。設定と逆の
/// 答えをコピー・移動の両向きで返し、投入した転送の控え（一覧の再試行が引き継ぐ値＝投入時の
/// 方針）を見る。
///
/// 落ちる条件: 答えを方針へ写さない（設定の値のまま投入する）、移動の答えがコピー側の旗へ
/// 入る（またはその逆）。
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
        .expect("設定ファイルを書けるべき");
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

/// ダイアログを出さない既定の 2 ペイン `C` は、**従来どおり設定の無人モードで**投入する
/// （#2017 で即投入の経路を壊していない）。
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
        "既定で宛先入力ダイアログを出した"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_unattended.lock().unwrap().as_slice(),
        &[Some(UnattendedPolicy::Skip)],
        "即投入の経路で設定の無人モードが届いていない"
    );
}

// ─── 別名でコピー / 移動（#1473） ─────────────────────────────────────────────

/// `copy-as` は **2 ペインで宛先の確認がオフでも**宛先入力ダイアログを開き、名前欄の初期値に
/// 出所の項目名を据える（#1473 の本題）。
///
/// 落ちる条件: 即投入の分岐を通って `transfer_dest_calls` が空（名前を訊く場が無い）、
/// `calls[0].3` が `Some("a.txt")` でない（出所名が初期値に座らない）、表題が素のコピーのまま。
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
        "宛先入力ダイアログが 1 回出るべき: {calls:?}"
    );
    assert_eq!(
        calls[0].0,
        crate::fl!("cmd-edit-copy-as"),
        "表題は別名でコピー"
    );
    assert_eq!(
        calls[0].1, "C:\\other_dir",
        "初期値は逆ペインの現在フォルダー"
    );
    assert_eq!(
        calls[0].3.as_deref(),
        Some("a.txt"),
        "名前欄の初期値は出所の項目名"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "キャンセルしたのに投入した"
    );
}

/// 素の `C` の宛先入力ダイアログには名前欄が**出ない**（#1473 が素のコピーへ漏れない）。
///
/// 落ちる条件: `handle_transfer_paths` 経由で `calls[0].3` が `Some`（打ち間違いで意図しない
/// 改名が起きる余地ができる）。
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
        "宛先入力ダイアログが 1 回出るべき: {calls:?}"
    );
    assert_eq!(calls[0].0, crate::fl!("toolbar-copy"), "表題は素のコピー");
    assert_eq!(calls[0].3, None, "素のコピーに名前欄が漏れた");
}

/// 2 件以上の選択で `copy-as` を押すと**断って知らせ**、ダイアログは開かない（#1473）。
///
/// 落ちる条件: `error_calls` が 0（黙って何もしない、または黙って 1 件目だけ運ぶ）、または
/// 宛先入力ダイアログが開く（名前を 2 件に配る手段が無いまま訊く）。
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
    assert_eq!(errors.len(), 1, "1 件だけと知らせるべき: {errors:?}");
    assert_eq!(errors[0].1, crate::fl!("error-transfer-as-single-only"));
    assert!(
        dialogs.transfer_dest_calls.lock().unwrap().is_empty(),
        "断ったのに宛先入力ダイアログを開いた"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに投入した"
    );
}

/// ダイアログで打った新しい名前が、**そのまま FS の `dest_names` へ届く**（#1473 の本題）。
///
/// 観測点は mock FS が `copy_items_partial` で受け取る `dest_names`——設定でもダイアログでも
/// ジョブへ届く形はこれ 1 つで、#1479 の集中複写と同じ口を通る。
///
/// 落ちる条件: `dest_name` に載せずに投入（元の名前で運ばれる）、または `is_redundant_transfer`
/// が同名扱いで止める。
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
        "転送を投入していない"
    );
    notifier.wait_for_completion(file_op::COPY_ITEMS);
    assert_eq!(
        setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
        &[vec![Some("b.txt".to_string())]],
        "ダイアログで打った名前が FS へ届いていない"
    );
}

/// 移動でも同じ経路（`is_move` の違いだけ）で新しい名前が届く（#1473）。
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
        "表題は別名で移動"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert_eq!(
        setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
        &[vec![Some("moved.txt".to_string())]],
        "移動で新しい名前が FS へ届いていない"
    );
}

/// 名前欄を出所と同じ・または空のまま確定したら、**素のコピーとして**投入する（#1473）。
///
/// 落ちる条件: `dest_name` に出所と同じ名前や空文字列が載る（空は FS で「名前のない項目」
/// を作りに行く）、または投入せずに止まる（宛先だけ変えて名前はそのまま、は正当な使い方）。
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
            "{typed:?}: 転送を投入していない"
        );
        notifier.wait_for_completion(file_op::COPY_ITEMS);
        assert_eq!(
            setup.fs.transfer_dest_names.lock().unwrap().as_slice(),
            &[vec![None]],
            "{typed:?}: 出所の名前のまま運ぶべき"
        );
    }
}

/// 宛先で名前にできない綴りを打ったら、**投入せずに断る**（#1473）。
///
/// 落ちる条件: `is_generatable_name` を通さず `dest_name` に載せて投入する（ローカルへの
/// 転送が `IFileOperation::CopyItem` の新名で失敗する）、または黙って元の名前で運ぶ
/// （利用者が名指しした名前を捨てる）。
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
    assert_eq!(errors.len(), 1, "無効な名前と知らせるべき: {errors:?}");
    assert_eq!(
        errors[0].1,
        crate::fl!("error-invalid-file-name", name = "a*b.txt"),
        "断る文言は無効なファイル名（打った名前つき）: {errors:?}"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに投入した"
    );
    assert!(
        setup.fs.transfer_dest_names.lock().unwrap().is_empty(),
        "断ったのに FS へ転送が届いた"
    );
}

// ─── フォルダーの中身を引き上げ（#1439） ───────────────────────────────────

/// 一覧のアクティブペインを `dir` へ据え、選択フォルダー 1 件（`sub`）をチェック済みにする。
fn setup_for_lift(setup: &mut TestSetup) -> Arc<MockDialogService> {
    use crate::presentation::windows::window_state::{FocusedPane, NavigationController};

    let dialogs = setup.attach_dialog_service();
    NavigationController::set_path(
        &mut setup.state,
        0,
        VirtualPath::from_string("C:\\test_dir"),
    )
    .expect("アクティブペインをカレントへ寄せられるべき");
    attach_checked_items(setup, vec![verify_dir("sub")], &[0]);
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    dialogs
}

/// `lift-contents` はメニュー / パレット / キー束縛が合流する id から実際のハンドラーへ
/// 配線されている（#1439）。落ちる条件: id を足しただけでディスパッチの腕を書き忘れる
/// （`HANDLED_ID_TABLES` には載るが実行しても無反応になる）。
#[test]
fn lift_contents_is_dispatched_to_its_handler() {
    let mut setup = TestSetup::new();
    let dialogs = setup_for_lift(&mut setup);
    dialogs.push_confirm_result(true);

    let res = with_modal_pump(&mut setup.state, |s, w| {
        FileOpsHandler::handle(w, s, menu::IDM_EDIT_LIFT_CONTENTS as u32)
    });

    assert!(res.is_some(), "ハンドラーへ配線されているべき");
    assert_eq!(
        dialogs.confirm_calls.lock().unwrap().len(),
        1,
        "引き上げは常に確認するべき"
    );
}

/// 引き上げ（#1439）は`MARK_CONSUMING_COMMANDS`に**一覧固定**（`ListOnly`）で載っている。
///
/// 対象は常にアクティブペインの一覧の選択（`pane_selection_entries`）で、ツリーに
/// フォーカスが移っていても対象は変わらない——`FollowsFocus` にすると、ツリーを選んだまま
/// コマンドパレットから実行したときに未マークのカーソル行がそのまま引き上げられる。
#[test]
fn lift_contents_consumes_marks_list_only() {
    use crate::presentation::command_handler::MarkTarget;

    assert!(
        super::MARK_CONSUMING_COMMANDS
            .iter()
            .any(|(id, target)| *id == menu::IDM_EDIT_LIFT_CONTENTS
                && *target == MarkTarget::ListOnly),
        "引き上げは (IDM_EDIT_LIFT_CONTENTS, MarkTarget::ListOnly) で表に載っているべき"
    );
}

/// 引き上げは**設定に関わらず常に確認する**（#1439）。「移動の確認」をオフのままでも
/// `confirm-lift-title` の文言で訊き、承諾すれば移動として投入する。
///
/// 落ちる条件: `before_move` の既定（オフ）に従って確認を出さない、または文言が素の移動
/// （`confirm-transfer-move*`）のまま。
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
    assert_eq!(calls.len(), 1, "確認ダイアログが出ていない: {calls:?}");
    assert_eq!(
        calls[0].0,
        crate::fl!("confirm-lift-title"),
        "見出しが引き上げ専用の文言でない"
    );
    notifier.wait_for_completion(file_op::MOVE_ITEMS);
    assert!(
        setup.state.ui.processing_tasks_count > 0,
        "承諾したのに移動を投入していない"
    );
}

/// 承諾しなければ投入しない（#1439。他の転送確認と同じ作法）。
#[test]
fn lift_contents_submits_nothing_when_the_confirmation_is_refused() {
    use crate::presentation::windows::window_state::FileOperationController;

    let mut setup = TestSetup::new();
    let dialogs = setup_for_lift(&mut setup);
    // 戻り値を積まない＝モックの既定 `false`（断る）。

    with_modal_pump(&mut setup.state, |s, w| {
        FileOperationController::handle_lift_contents(s, w)
    });

    assert_eq!(
        dialogs.confirm_calls.lock().unwrap().len(),
        1,
        "確認ダイアログが出ていない"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに投入した"
    );
}

/// Shell 一覧（`shell:Desktop`）でフォルダー行を選んだ状態にする（#2414）。行の表示名は
/// パス末尾と違えておく（Shell 一覧の表示名は拡張子非表示・`desktop.ini` に従う）。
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

/// Shell 一覧からの引き上げは、カレント（`::{GUID}`）ではなく**行の親**へ運ぶ（#2414）。
///
/// 観測は投入時に登録される Undo の文脈（宛先ディレクトリと宛先 FS を持つ）。落ちる条件:
/// 宛先をカレント（`::{B4BFCC3A…}`）のまま渡す、宛先 FS をペインの `ShellFileSystem` にする、
/// または Shell 一覧の分岐が無く書き込み不可で断って投入まで届かない。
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
    assert!(errors.is_empty(), "断る理由は無い: {errors:?}");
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
        .expect("引き上げ（move）を投入して Undo の文脈を登録するべき");
    assert!(pending.is_move);
    assert_eq!(
        pending.dest_dir,
        std::path::PathBuf::from(r"C:\Users\u\Desktop"),
        "宛先は行の親（実デスクトップ）"
    );
    assert!(
        is_same_filesystem(
            pending.dest_fs.as_ref(),
            setup.state.services.file_system.as_ref()
        ),
        "宛先 FS はローカル FS"
    );
}

/// `shell:Desktop` はユーザーとパブリックのデスクトップが混在する。親が割れた選択は宛先が
/// 1 つに定まらないので、確認を出さずに断る（#2414）。落ちる条件: 先頭行の親へ黙って運ぶ。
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
    assert_eq!(errors.len(), 1, "割れた親を知らせるべき: {errors:?}");
    assert_eq!(errors[0].1, crate::fl!("error-lift-scattered"));
    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "断ったのに確認ダイアログを出した"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに投入した"
    );
}

/// フォルダー以外が選択に混ざっていれば断る（#1439）。
///
/// 落ちる条件: エラーを出さずにファイルだけ黙って除外する、またはフォルダーごと投入する
/// （引き上げはフォルダーの中身を展開する操作なので、ファイルには意味を持たない）。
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
    .expect("アクティブペインをカレントへ寄せられるべき");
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
    assert_eq!(errors.len(), 1, "フォルダーだけと知らせるべき: {errors:?}");
    assert_eq!(errors[0].1, crate::fl!("error-lift-folders-only"));
    assert!(
        dialogs.confirm_calls.lock().unwrap().is_empty(),
        "断ったのに確認ダイアログを出した"
    );
    assert_eq!(
        setup.state.ui.processing_tasks_count, 0,
        "断ったのに投入した"
    );
}

// ─── マーク無しで操作コマンドが来たときの門番（#1484） ──────────────────────

/// 表に載せた id が全部**実在し、実際にディスパッチされる**こと（#1484）。
///
/// 綴りだけの誤りはコンパイルで落ちるが、「配線されていない id を門番だけが知っている」は
/// 落ちない——その id はメニューにもキーにも現れないので、門番は永久に空振りする。
/// #1197 の `every_command_id_reaches_a_handler` と同じ入力（`HANDLED_ID_TABLES`）で測る。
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
            .unwrap_or_else(|| panic!("id={id} は定義済みの IDM_* ではない"));
        assert!(
            handled.contains(id),
            "{name} はどのハンドラーからもディスパッチされない（門番だけが知っている id）"
        );
    }
}

/// 表に重複が無いこと（#1484）。重複しても動作は変わらないが、種別を整理したときの
/// 消し忘れがそのまま残る。
#[test]
fn the_mark_consuming_table_has_no_duplicates() {
    let unique: std::collections::BTreeSet<usize> = super::MARK_CONSUMING_COMMANDS
        .iter()
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(unique.len(), super::MARK_CONSUMING_COMMANDS.len());
}

/// 表に**載せていない**コマンドが門番に引っかからないこと（#1484）。
///
/// 「開く」「情報の表示」「パスの複写」は対象がマーク集合ではないので、`Nothing` を選んでも
/// これまでどおり動かなければならない。**表に足しすぎたときに落ちる向き**の検査で、
/// `every_mark_consuming_command_is_defined_and_dispatched`（載せた id が実在するか）とは
/// 反対側を見る。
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
            "{name} は対象がマーク集合ではないので門番に載せない"
        );
    }
}

/// 転送・削除の派生コマンドが**フォーカス追随**で表に載っていること（#2271）。
///
/// どれも対象を `selection_operation_items` / `selection_sources_inner`（`last_focused_pane` で
/// 分岐する）から採る。落ちる条件: 表から外れる（`nothing` / `mark` でもマーク無しでカーソル行が
/// 運ばれ・消される）、または `ListOnly` に分類される（ツリーで押した操作が門番で黙って死ぬ）。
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
            "{name} は (_, MarkTarget::FollowsFocus) で表に載っているべき"
        );
    }
}

/// 名前が `IDM_EDIT_COPY` / `IDM_EDIT_MOVE` / `IDM_EDIT_DELETE` / `IDM_EDIT_CUT` /
/// `IDM_TRANSFER_` で始まる id は**全部**表に載っていること（#2271）。
///
/// #2271 は、転送・削除の派生（集中複写・別名・条件付き・除外）を後から足したときに表へ
/// 載せ忘れた形だった。この接頭辞の id は今のところ例外なく「マーク集合を運ぶ / 消す」動詞
/// なので、**この接頭辞で名付けた**派生を足して載せ忘れればここで落ちる。別の接頭辞
/// （`IDM_FILE_*` / `IDM_DIR_*` 等）で足した操作は見張らない——そちらは足した人が表へ載せる。
/// 載せない派生をこの接頭辞で足すなら、その理由を書いたうえでここに除外を足すこと。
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
                "{name} は転送 / 削除の動詞なのに門番の表に載っていない"
            );
        }
    }
    // 接頭辞の照合が空振りすると何も検査せずに緑になる（`ALL_MENU_IDS` の名前の形が変わった等）。
    assert!(
        seen >= 18,
        "接頭辞に一致した id が {seen} 件しかない（照合が空振りしている）"
    );
}

/// 門番のテスト用に、`[confirmations]` を書いた設定ファイルを持つ `TestSetup` を組む。
///
/// **config は実ファイルへ書く**。`WindowState::new` へ渡す `AppConfig` は起動時の復元に
/// 使われるだけで、`WindowState::confirmation_policy` が読むのは `ConfigRepository`
/// （＝ファイル）のほう。ここを取り違えると、設定が届いていないのに緑になる。
fn setup_with_unmarked_action(action: &str) -> TestSetup {
    let setup = TestSetup::new();
    write_confirmations(&setup, &format!("unmarked_action = \"{action}\"\n"));
    assert_eq!(
        setup.state.confirmation_policy().unmarked,
        crate::domain::confirm_policy::UnmarkedAction::from_config_str(Some(action)),
        "設定がリポジトリ経由で届いていない"
    );
    setup
}

/// 一覧へ項目を据え、フォーカスを一覧の `focused` 行に置く。`checked` はチェック済みの行。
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

/// 一覧のチェック済み行（表示順）。
fn checked_rows(setup: &TestSetup) -> Vec<i32> {
    setup.state.ui.pane_manager.panes[0]
        .active_tab()
        .list_view
        .as_ref()
        .expect("一覧を据えてあるべき")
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

/// 既定（`operate`）ではこれまでどおり通す（#1484）。**現行挙動そのもの**を固定する。
#[test]
fn the_default_unmarked_action_lets_every_command_through() {
    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    for (id, _) in super::MARK_CONSUMING_COMMANDS {
        assert!(
            super::CommandHandler::passes_unmarked_gate(&mut setup.state, *id),
            "id={id} が既定の設定で止められた"
        );
    }
    assert!(
        checked_rows(&setup).is_empty(),
        "既定でマークを付けてはならない"
    );
}

/// `nothing`: マークが無ければ操作コマンドを通さず、**マークも付けない**（#1484）。
#[test]
fn nothing_blocks_the_command_without_marking() {
    let mut setup = setup_with_unmarked_action("nothing");
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);

    assert!(!super::CommandHandler::passes_unmarked_gate(
        &mut setup.state,
        menu::IDM_EDIT_DELETE
    ));
    assert!(
        checked_rows(&setup).is_empty(),
        "「何もしない」がマークを付けた"
    );
}

/// `mark`: 1 回目でカーソル行にマークが付き操作は起きない。**2 回目は通る**（#1484）。
///
/// 「もう一度押せば実行される」は設定の説明そのものなので、1 回目だけを見て緑にしない。
#[test]
fn mark_checks_the_cursor_row_and_the_second_press_runs() {
    let mut setup = setup_with_unmarked_action("mark");
    seed_list_for_gate(&mut setup, two_files(), 1, &[]);

    assert!(
        !super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_COPY),
        "1 回目は操作を起こさない"
    );
    assert_eq!(
        checked_rows(&setup),
        vec![1],
        "カーソル行がマークされていない"
    );

    assert!(
        super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_COPY),
        "マークが付いた後の 2 回目は通る"
    );
    assert_eq!(checked_rows(&setup), vec![1], "2 回目でマークが動いた");
}

/// `mark` でも `..` にカーソルがあるときは何もしない（#1484 / #1274）。
///
/// `..` はファイル操作の対象にならないので、マークを付けても次の一手が同じ場所で止まる。
/// **判定は種別で行う**——実ビュー任せにするとモックが弾かない分だけテストが優しくなる。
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
    assert!(checked_rows(&setup).is_empty(), "`..` をマークした");
}

/// チェックが 1 件でもあれば、設定に関係なく通す（#1484）。
#[test]
fn an_existing_mark_lets_the_command_through() {
    for action in ["mark", "nothing"] {
        let mut setup = setup_with_unmarked_action(action);
        seed_list_for_gate(&mut setup, two_files(), 0, &[1]);

        assert!(
            super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_DELETE),
            "{action}: マーク済みなのに止められた"
        );
        assert_eq!(checked_rows(&setup), vec![1], "{action}: マークが増えた");
    }
}

/// 設定を解くのは、チェックが 1 件も無いと分かってからにする（#1917）。
///
/// マーク済みの通常経路——コピー・移動・削除のほぼ全部——は `has_any_checked()` で素通り
/// するので、そこで `ConfigStore::load()`（＝ファイル読み + TOML 解析）を払う理由が無い。
///
/// **対照（マーク無し）と対で測る**。`load` を 1 度も呼ばない実装でも「0 回」は成立するので、
/// 止まる側で回数が伸びることまで見ないと、この検査は空振りしたまま緑になる。
///
/// 数える口を `state.services.config_repository` へ据えるのは、そこが
/// `WindowState::confirmation_policy` の読む先そのものだから——`WindowState::new` へ渡す
/// `AppConfig` は起動時の復元に使われるだけで、こちらの経路には現れない。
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

    /// `unmarked_action = "nothing"` を返す数え口を据え、`load` の回数を返す。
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
        "マーク済みなのに止められた"
    );
    assert_eq!(
        loads.load(Ordering::SeqCst),
        0,
        "マーク済みの通常経路で設定を読んでいる"
    );

    // 対照：マークが無ければ止まり、**そのときは**設定を読む。
    let mut setup = TestSetup::new();
    seed_list_for_gate(&mut setup, two_files(), 0, &[]);
    let loads = count_loads(&mut setup);
    assert!(
        !super::CommandHandler::passes_unmarked_gate(&mut setup.state, menu::IDM_EDIT_DELETE),
        "マーク無しで `nothing` なのに通った"
    );
    assert!(
        loads.load(Ordering::SeqCst) >= 1,
        "設定を読まずに止めた——この検査は `load` を数えられていない"
    );
}

/// ツリーにフォーカスがあるとき、**素通りするのは対象がフォーカスに追随するコマンドだけ**
/// （#1484 / PR#1914 のレビュー指摘）。
///
/// ツリーの対象はノードそのもので、マークという概念が無い——ここを見ないと、ツリーで押した
/// 削除が「マークが無い」で黙って死ぬ。**一方で `ListOnly` を素通りさせてはいけない**：
/// 複製・分割・属性変更は `panes[active_idx]` を直に引くので、ツリーを選んだままでも対象は
/// 一覧のマーク集合になる。素通りすると未マークのカーソル行がそのまま操作される。
///
/// **表の全項目を分類どおりに測る**——1 件だけ見る形では、どれかが別の分類へ移ったときに
/// 素通りする。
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
            // 書庫の外なので、書庫の中だけ一覧固定になるものはフォーカス追随と同じ扱い。
            MarkTarget::FollowsFocus | MarkTarget::ListOnlyInArchive => assert!(
                passed,
                "id={id} はフォーカス追随なのにツリーフォーカスで止められた"
            ),
            MarkTarget::ListOnly => assert!(
                !passed,
                "id={id} は対象が一覧固定なのにツリーフォーカスで素通りした\
                 （未マークのカーソル行がそのまま操作される）"
            ),
        }
    }
    assert!(
        checked_rows(&setup).is_empty(),
        "「何もしない」がマークを付けた"
    );

    // カレントを書庫の中へ移すと、`ListOnlyInArchive` は一覧固定側へ変わる（#1364）。
    // `handle_extract_paths` はここで `extract_from_open_archive` へ分岐し、そちらは
    // `pane_selection_entries`＝一覧固定なので、素通りさせると書庫の中のカーソル項目が
    // マーク無しで取り出される（PR#1914 の 2 巡目の指摘）。
    open_an_archive_in_the_active_pane(&mut setup);
    for (id, target) in super::MARK_CONSUMING_COMMANDS {
        let passed = super::CommandHandler::passes_unmarked_gate(&mut setup.state, *id);
        match target {
            MarkTarget::FollowsFocus => {
                assert!(passed, "id={id} はフォーカス追随なのに書庫の中で止められた")
            }
            MarkTarget::ListOnly | MarkTarget::ListOnlyInArchive => assert!(
                !passed,
                "id={id} は書庫の中では対象が一覧固定なのに素通りした"
            ),
        }
    }
    assert!(
        checked_rows(&setup).is_empty(),
        "「何もしない」がマークを付けた（書庫の中）"
    );
}

/// アクティブペインのカレントを書庫の中（`archive://`）へ移す。
///
/// 実体は要らない——門番が見るのは `VirtualPath::is_in_archive()` だけで、`handle_extract_paths`
/// が分岐に使うのと同じ値。`internal_path` を空にすると「書庫のルート」になる。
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
        "書庫の中へ移せていない"
    );
}

/// 分類が両方とも実在すること（#1484）。
///
/// `a_tree_focus_bypasses_only_the_focus_following_commands` は表を走査するので、片方の分類が
/// 空になっても緑のまま通る——**分類を 1 つに畳んだ退行**（レビュー指摘の修正を巻き戻した形）が
/// 見えなくなる。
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
            "{kind:?} のコマンドが 1 つも無い"
        );
    }
}

/// 表に無いコマンドは、マークが無くても止まらない（#1484）。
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
            "id={id} が門番に引っかかった"
        );
    }
}

/// マークの控え（#1394）は門番と同じ判定で「一覧のマークを消費するか」を決める。
///
/// ツリーにフォーカスがあるときのフォーカス追随コマンドは対象がツリーのノードなので、控えると
/// マークを使っていない操作が前の世代を潰す。逆に一覧固定のコマンドはツリーにフォーカスが
/// あっても一覧のマークを消費する。表に無い id は消費しない。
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
        "ツリーにフォーカスがあるときの削除はツリーのノードが対象"
    );
    assert!(
        super::CommandHandler::consumes_list_marks(&setup.state, menu::IDM_FILE_DUPLICATE),
        "複製はフォーカスに依らず一覧のマークを消費する"
    );
}

// ─── ファイル一括作成（#2678）─────────────────────────────────────────

/// 入口: ローカルの物理フォルダーでなければダイアログを出さずに断る（`[keybindings]` のキーは
/// メニューの淡色を通らないので、入口でも見る）。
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

/// 入口 → ダイアログ → ジョブ: ダイアログへは一覧の（フィルター前の）名前が既存として渡り、
/// 確定した名前で現在地へ作られ、履歴と結果の受け皿が同じジョブで登録される。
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
    assert_eq!(calls.len(), 1, "ダイアログが 1 回開くべき");
    assert!(
        calls[0].existing.contains("MEMO 01.TXT"),
        "一覧の名前が大文字小文字を区別せず既存として渡るべき"
    );
    assert!(
        calls[0].kinds[0].template.is_none(),
        "先頭の種類は空ファイルであるべき"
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
        "履歴の文脈が登録されるべき"
    );

    notifier
        .wait_for_completion(crate::application::job_manager::file_op::CREATE_FILES_FROM_TEMPLATE);
    assert!(dir.path().join("a1.txt").is_file());
    assert!(dir.path().join("a2.txt").is_file());
}

// ---- 似た名前のフォルダーへの自動仕分け（#1368） ----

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

/// 仕分けの標準の一覧（`C:\test_dir`）: フォルダー 2 つとファイル 2 つ。ファイル（添字 2, 3）を選ぶ。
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

/// 確定した行は、1 回の転送として投入され、各項目が `rel_dir = [仕分け先]` を持つ。
///
/// 落ちる条件: 転送が 2 件以上に割れる（Undo が N 回要る）、`rel_dir` が空（仕分け先に入らず
/// 宛先直下へ運ぶ）、移動の旗や宛先がずれる。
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
    assert_eq!(reports.len(), 1, "仕分けは 1 回の転送であるべき");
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

/// プレビューでチェックを外した行（確定値に載らない行）は運ばれない。
///
/// 落ちる条件: 選択の全項目を運ぶ（rows を無視する）。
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

/// ダイアログをキャンセルしたら何も投入しない。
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

/// 検索結果などの合成ビューでは、ダイアログを開く前に断る（行が「その場所の直下」を表さない）。
///
/// 落ちる条件: 合成ビューでダイアログを開く。
#[test]
fn sort_similar_refuses_synthetic_view() {
    let mut setup = TestSetup::new();
    attach_sort_listing(&mut setup);
    let dialogs = setup.attach_dialog_service();
    let (_notifier, _rx) = setup.attach_job_manager_capturing();
    // 対照: 実フォルダーではダイアログを開く。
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

/// ツリー側にフォーカスがあるときは、ダイアログを開く前に断る。
///
/// 落ちる条件: ツリー起点でも一覧の選択を仕分けようとする。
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

/// 出所の FS が書き込めないとき、移動は選べない（`move_allowed` が偽）。書ける FS では真。
///
/// 落ちる条件: 読み取り専用の出所でも移動を許す（出所から消せない移動を投入する）。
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
        "対照: 書ける出所では移動を選べる"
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

/// 選んだフォルダー自身は、同じ場所の候補から除かれる（自分の中へは運べない）。
///
/// 落ちる条件: `excluded` が空のまま、選んだフォルダーが仕分け先の候補に残る。
#[test]
fn sort_similar_request_excludes_selected_folder() {
    let mut setup = TestSetup::new();
    // ABC商事（フォルダー, 添字 0）とガイド資料.txt を選ぶ（ファイルの行き先はガイドだけ）。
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

/// 反対ペインにもフォルダーがあれば走査対象は 2 件になり、それを選ぶと宛先は反対ペインのカレント。
///
/// 落ちる条件: 反対側が走査対象に載らない、または選んでも宛先がこのフォルダーのまま。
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
    assert_eq!(calls[0].targets.len(), 2, "このフォルダーと反対側の 2 件");
    let reports: Vec<_> = setup.state.ui.pending_transfer_report.values().collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].dest,
        *setup.state.ui.pane_manager.panes[1].get_current_path()
    );
    assert_eq!(reports[0].sources[0].rel_dir, vec!["ガイド".to_string()]);
}

/// 展開済みのフォルダーを 1 つ持つツリーと、絞り込みの入口になるアドレスバーを据える（#2742）。
///
/// ノードはアクティブペインの現在地（`C:\test_dir`）そのものにし、選択は空にしておく。
/// こうしないと `tree-reveal-current` が揃え直す先を見つけられず、隠れたツリーへ作用しても
/// 観測できない（門番を外しても検査が通る）。
fn setup_with_expanded_tree() -> TestSetup {
    use crate::tests::mocks::{MockAddressBar, MockTreeView};

    let mut setup = TestSetup::new();
    let current = setup.state.ui.pane_manager.panes[0]
        .get_current_path()
        .clone();
    let VirtualPath::Physical(current_path) = current.clone() else {
        panic!("前提: 現在地は物理パス: {current:?}");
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
    assert!(tv.model.borrow().is_node_expanded(0), "前提: 展開済み");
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
        .expect("ツリーが据わっている")
        .is_node_expanded(0)
}

/// `WM_COMMAND` の合流点（キー割り当て・`steps`・メニュー・パレットが全部通る）から実行する。
fn dispatch(setup: &mut TestSetup, id: usize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    // SAFETY: 実ウィンドウを持たないテスト状態に対する同期呼び出し。ポインタは渡さない。
    unsafe {
        super::CommandHandler::handle(
            HWND(std::ptr::null_mut()),
            &mut setup.state,
            WPARAM(id),
            LPARAM(0),
        );
    }
}

/// ツリーが隠れている間は、ツリー系コマンドを合流点から実行しても何も起きない（#2742）。
///
/// **落ちる条件**: 門番（`passes_tree_visibility_gate`）が無い——`enabled: is_tree_visible` は
/// キー割り当てからの実行には効かない（効くのはメニュー・パレットの表示と `steps` の実行直前の
/// 検査だけ）ので、キー割り当てで届いた実行が隠れたツリーを畳み（`expanded_tree_nodes` に保存されて次の起動まで残る）、見えない絞り込みへ
/// 打鍵を吸わせる。`toggle-tree-lock` だけは `TreeController::toggle_lock` も入口で同じ検査を
/// 持つので、門番を外してもこの検査では落ちない（二重の守り）。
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
            failures.push(format!("{name}: 隠れたツリーを畳んだ"));
        }
        if setup.state.ui.ui_components.omnibar_mode != mode_before {
            failures.push(format!("{name}: 見えないツリーの絞り込みへ入った"));
        }
        let selected_after = setup
            .state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.selected_node());
        if selected_after != selected_before {
            failures.push(format!("{name}: 隠れたツリーの選択を動かした"));
        }
        if setup.state.ui.tree_view_state.locked {
            failures.push(format!("{name}: 隠れたツリーへロックを立てた"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// 対照: ツリーが出ていれば同じ合流点から実行して効く（#2742）。
///
/// **落ちる条件**: 門番が塞ぎすぎる（表示中まで弾く／表に無い id まで弾く）。
#[test]
fn tree_commands_act_while_the_tree_is_visible() {
    use crate::presentation::components::omnibar::OmnibarMode;

    let mut setup = setup_with_expanded_tree();
    setup.state.ui.layout_state.show_tree_view = true;
    dispatch(&mut setup, menu::IDM_TREE_COLLAPSE_ALL);
    assert!(!tree_root_expanded(&setup), "表示中のツリーは畳む");

    let mut setup = setup_with_expanded_tree();
    setup.state.ui.layout_state.show_tree_view = true;
    dispatch(&mut setup, menu::IDM_TREE_FILTER);
    assert_eq!(
        setup.state.ui.ui_components.omnibar_mode,
        OmnibarMode::TreeFilter,
        "表示中のツリーなら絞り込みへ入る"
    );
}

/// 門番の表（`TREE_VISIBLE_COMMANDS`）が、レジストリで「ツリー表示中だけ有効」なコマンドの
/// 集合と一致する（#2742）。
///
/// 集合はレジストリから導く: 既定の文脈で `tree_visible` だけを立てたときに `enabled` が
/// 偽→真へ変わるコマンド。
///
/// **落ちる条件**: `enabled: is_tree_visible` のツリー系コマンドを足して表へ載せ忘れる
/// （キー割り当てから隠れたツリーに作用する穴が再び開く）／表に残った id が
/// レジストリ側で別の条件に変わる。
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

/// フォルダーバー（#1431）のトグルは `show_folder_bar` を反転し、帯の高さへ追随する。
/// 既定は OFF。ツールバー・ステータスバーは動かさない。
#[test]
fn toggle_folder_bar_flips_and_relayouts() {
    use crate::presentation::constants::layout;

    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let dpi = setup.state.ui.theme_state.theme.dpi;
    let id = menu::IDM_VIEW_FOLDER_BAR as u32;

    assert!(!setup.state.ui.layout_state.show_folder_bar, "既定は非表示");
    let hidden = setup.state.header_band_height();
    assert_eq!(hidden, layout::header_band_height(dpi, true, false));

    assert!(ViewHandler::handle(window, &mut setup.state, id).is_some());
    assert!(setup.state.ui.layout_state.show_folder_bar, "1 回で表示");
    assert_eq!(
        setup.state.header_band_height(),
        layout::header_band_height(dpi, true, true),
        "表示したらフォルダーバー行のぶん帯が伸びる"
    );
    assert!(setup.state.header_band_height() > hidden);
    assert!(
        setup.state.ui.layout_state.show_toolbar,
        "ツールバーは動かない"
    );
    assert!(
        setup.state.ui.layout_state.show_status_bar,
        "ステータスバーは動かない"
    );

    // その場で config へ保存する。保存しないと、設定ダイアログ（ディスク上の値でチェックを起こし
    // OK で書き戻す）を別の用件で OK しただけでバーが消える（#1431 のセルフレビュー）。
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
    assert!(saved(&setup), "表示にした状態が保存されている");

    assert!(ViewHandler::handle(window, &mut setup.state, id).is_some());
    assert!(
        !setup.state.ui.layout_state.show_folder_bar,
        "もう 1 回で戻る"
    );
    assert_eq!(setup.state.header_band_height(), hidden);
    assert!(!saved(&setup), "隠した状態も保存されている");
}
