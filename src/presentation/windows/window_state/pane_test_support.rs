//! ペイン系コントローラー（#889 分割）のテスト共有ヘルパ。
//!
//! 分割前は `pane_controller.rs` の `mod tests` に同居していた `create_test_state` 等を、
//! 各コントローラーのテストから使えるよう集約する。個々のコントローラーファイルは自分の関心軸の
//! テストだけを持ち、状態生成やモック差し込みの共通部はここへ寄せる。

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

/// 指定した `MockFileSystem` を Pane / WindowServices の両方に据えたテスト用 `WindowState` を作る。
pub(crate) fn create_test_state_with_fs(fs: Arc<MockFileSystem>) -> WindowState {
    create_test_state_observing_dialogs(fs).0
}

/// [`create_test_state_with_fs`] と同じ状態を作り、据えた `MockDialogService` も返す。
/// エラー通知（`ErrorPresenter::notify_parts` は `toast_manager` 未設定ならダイアログへ落ちる）を
/// 観測したいテスト用。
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
            // テストのペインでは状態オーバーレイのプロバイダーを登録しない。登録すると
            // 一覧を組むテストがそのたびに外部プロセスを起こす。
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

/// `state` へ 2 つ目のペインを追加する（アクティブは `C:\`、FS は 1 つ目と同じもの）。
///
/// 「別ペインの操作が投入元ペインの待ちを巻き込まない」ことを検証するテスト用
/// （#1087 の複製一意名解決 / #1106 のリンク参照先解決）。単一ペインの状態では、ペインを
/// 見ないキャンセルと見るキャンセルが区別できず、この種のバグが素通りする。
pub(crate) fn push_second_pane(state: &mut WindowState) {
    let pane = Pane::new(
        VirtualPath::from_physical(PathBuf::from("C:\\")),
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

/// 空の `MockFileSystem` を据えたテスト用 `WindowState` を作る（アクティブは `C:\`）。
pub(crate) fn create_test_state() -> WindowState {
    create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])))
}

/// 列挙要求のパスを記録するだけの `ListDirectoryNotifier`。
struct CapturingListNotifier {
    tx: std::sync::Mutex<std::sync::mpsc::Sender<VirtualPath>>,
}

impl crate::application::job_manager::ListDirectoryNotifier for CapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self.tx.lock().unwrap().send(completion.path);
    }
}

/// 列挙ジョブを実行する `JobManager` を据え、**投入先パスの受信口**を返す（#977 の定型）。
///
/// テスト用 `WindowState` は `job_manager: None` で始まるため、これが無いと
/// `NavigationController::request_navigation` がジョブ投入前に return してしまい、
/// 「どこへ遷移しようとしたか」を観測できない（戻り値だけ見て常に緑になる）。
///
/// 列挙そのものは失敗してよい（`MockFileSystem` に無いパスでも通知は飛ぶ）。見たいのは
/// **要求されたパス**であって列挙結果ではない。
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

/// `load()` が固定の `AppConfig` を返すテスト用 ConfigStore（保存は破棄）。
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

/// 保存された `AppConfig` を覚えるテスト用 ConfigStore。`load()` は**最後に保存された内容**を
/// 返すため、保存 → 再読込（＝フォルダーを開き直したときの復元）まで 1 つの店子で辿れる。
///
/// [`FixedConfigStore`] は保存を捨てるので「保存されたか」を観測できない。永続化そのものが要件
/// （#478 系のフォルダー単位設定）のテストはこちらを使う。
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

/// active タブに観測可能な `MockListView` を差し込み、モデル項目を覗く Arc を返す。
pub(crate) fn attach_mock_list_view(
    state: &mut WindowState,
) -> Arc<std::sync::Mutex<Vec<FileItem>>> {
    attach_mock_list_view_observed(state).0
}

/// [`attach_mock_list_view`] と同じ差し込みを行い、ビュー内プレースホルダー（#897）の状態を
/// 覗く Arc も返す。列挙のライフサイクルに沿った遷移を検証するテスト用。
pub(crate) fn attach_mock_list_view_observed(
    state: &mut WindowState,
) -> (
    Arc<std::sync::Mutex<Vec<FileItem>>>,
    Arc<std::sync::Mutex<crate::presentation::itemviews::item_list_view::ViewPlaceholder>>,
) {
    attach_mock_list_view_observed_on(state, 0)
}

/// [`attach_mock_list_view_observed`] のペイン指定版（#1961）。
///
/// 左右のペインが**同じ失敗を同時に抱える**形（デュアルペインで同じ暗号化書庫を開く）では、
/// 逆ペインにもビューが要る——プレースホルダーを立てる側は `list_view` を持つタブにしか
/// 書けないので、片方だけ差し込むと「逆ペインは何も見せていない」が素通りする。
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

/// ビュー（一覧／ツリー）のビューポート窓＝表示 index の半開区間 `[start, end)` を、
/// モックへ差し込んだ後も覗くための観測ハンドル（#1104 / #1116）。`None` は窓なし。
pub(crate) type ViewportHandle = Arc<std::sync::Mutex<Option<(usize, usize)>>>;

/// [`attach_mock_list_view`] のビューポート付き版（#1116）。先頭 `rows` 行だけが見える
/// `MockListView` を差し込み、窓の観測ハンドルを返す（`Box` へ入れた後も窓の移動を覗ける）。
///
/// モデルは呼び出し側が（`apply_items_to_pane` 等で）載せる。窓の行数はモデル件数に依らず
/// `rows` のままで、`ensure_visible` のプログラム的スクロールで位置だけが動く。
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

/// [`attach_mock_list_view_with_viewport`] の**安定 ID ずらし**版（#1121）。安定 ID を
/// 「表示 index + `stable_id_base`」にして、駆動側がロール解決のキーに表示 index と安定 ID の
/// どちらを使っているかをテストで固定する。
///
/// 実モデルの安定 ID は source index で、保存済みソートの適用後や `append_items` 後は表示 index と
/// **一致しない**。恒等のままのモックでは、表示 index を安定 ID の代わりに使う取り違え
/// （解決結果が別の行へ載る #548 の誤適用）が素通りする。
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

/// Win32（`SHGetFileInfoW` / シェルプロパティ）を呼ばないロール解決バックエンド。関心が
/// 「どの行へ投入したか」だけのテスト用（#1104 / #1116 / #1105）。解決値は kind ごとに固定でよい。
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

/// ロール解決ジョブの投入を観測できる状態にする。実 `JobManager`（結果通知は Noop）と
/// スタブのバックエンドを差し込む。投入は in-flight として記録されるので、ジョブの完了を
/// 待たずに観測できる（#1104 / #1116）。
///
/// 同期状態（#1105）・ゾーン（#1373）のバックエンドも差し替える。差し替えないと、テストの
/// ワーカースレッドが実パスに対してシェルのプロパティストア／`Zone.Identifier` ストリームを
/// 開きに行く。
pub(crate) fn enable_role_resolve_jobs(state: &mut WindowState) {
    state.services.job_manager = Some(crate::application::job_manager::JobManager::new(Arc::new(
        CapturingFileOperationNotifier::new(),
    )));
    state.services.role_resolver = Arc::new(StubRoleResolver);
    state.services.sync_status_resolver = Arc::new(StubRoleResolver);
    state.services.zone_id_resolver = Arc::new(StubRoleResolver);
    state.services.metadata_resolver = Arc::new(StubRoleResolver);
}

/// 先頭 `rows` 行だけが見える一覧へ `items` を載せ、ロール解決を「その時点の可視範囲で
/// seed 済み」の状態にする（#1116）。列挙完了の経路（`apply_items_to_pane`）をそのまま通すので、
/// 投入済みの範囲は実アプリと同じ「可視範囲＋バッファ」になる。返り値は窓の観測ハンドル。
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

/// 非同期解決のセルテキスト（#1105）を、モックを `Box` へ入れた後も覗くための観測ハンドル。
pub(crate) type CellTextsHandle = Arc<
    std::sync::Mutex<
        std::collections::HashMap<
            (usize, crate::presentation::itemviews::columns::ColumnId),
            String,
        >,
    >,
>;

/// [`seed_list_with_viewport`] のセルテキスト観測付き版（#1105）。`AppMessage::RoleResolved` を
/// 処理した結果が、どの安定 ID・どの列へ反映されたかを検証するテスト用。
pub(crate) fn seed_list_with_viewport_observing_cells(
    state: &mut WindowState,
    items: Vec<FileItem>,
    rows: usize,
) -> CellTextsHandle {
    seed_list_with_viewport_observing_measurement(state, items, rows).cells
}

/// 一覧へ載った計算結果（#39 / #1426）を、モックを `Box` へ入れた後も覗くためのハンドル束。
pub(crate) struct MeasurementHandles {
    /// サイズ列のセルテキスト（`(安定 ID, 列)` → 表示文字列）。**実測**（`apply_resolved_cell_text`）
    /// で書かれた値だけが載る。
    pub cells: CellTextsHandle,
    /// 永続キャッシュ（#1415）から復元された値（`(安定 ID, 列)` → 表示文字列）。
    /// `apply_cached_cell_text` で書かれた値だけが載り、`cells` とは別のハンドル
    /// （実ビューの `stale` 印に相当）。
    pub cached_cells: CellTextsHandle,
    /// 比較キーへ載せられた `(安定 ID, バイト数)`（#1426）。
    pub measured: Arc<std::sync::Mutex<Vec<(usize, u64)>>>,
    /// 反映で並べ替えが起きる状態にするスイッチ（実ビューはサイズ列で並べ替え中なら並べ替える）。
    pub reorder: Arc<std::sync::Mutex<bool>>,
}

/// [`seed_list_with_viewport`] の計算結果観測付き版（#1105 / #1426）。表示（セルテキスト）と
/// 比較キー（数値）のどちらへ、どの安定 ID で反映されたかを検証するテスト用。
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

/// アクティブタブの一覧で、安定 ID `index` の行へアイコン解決が投入済みか（#1116）。
pub(crate) fn icon_role_submitted(state: &WindowState, index: usize) -> bool {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state.ui.roles_updater.is_in_flight(
        view_id,
        index,
        crate::application::roles_updater::RoleKind::Icon,
    )
}

/// アクティブタブの一覧で、安定 ID `index` の `kind` に**今投入されている**ジョブ ID（#883）。
///
/// 完了通知（`RoleResolvedPayload`）を組み立てるテスト用。本番では結果がジョブ自身の ID を
/// 載せて返り、`mark_resolved` が in-flight と照合する。ID を決め打ちすると照合に落ちて
/// 「通知が届いても何も起きない」テストになるので、必ずここから採る。投入されていなければ
/// panic する（テストの前提が崩れていることを黙って通さない）。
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
        .unwrap_or_else(|| panic!("安定 ID {index} の {kind:?} が in-flight でない"))
}

/// アクティブタブの一覧で、安定 ID `index` の行へサムネイル生成が投入済みか（#534/#883）。
/// グリッド表示のフォルダーだけゲートが立つため、詳細表示では偽であること自体が要件。
pub(crate) fn thumbnail_role_submitted(state: &WindowState, index: usize) -> bool {
    let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
    state.ui.roles_updater.is_in_flight(
        view_id,
        index,
        crate::application::roles_updater::RoleKind::Thumbnail,
    )
}

/// アクティブタブの一覧で、安定 ID `index` の行へクラウド同期状態の解決が投入済みか（#1105）。
/// 「状態」列を出していないフォルダーではここが偽であること自体が要件（無駄なシェル I/O を
/// 走らせない）なので、真偽どちらの向きでも検証に使う。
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

// ─── 監視を持たない FS（クラウド・接続型）の検証用 (#1310) ──────────────────────

/// Google Drive の `VirtualPath` を `(id, 表示名)` の連なりから組む。
///
/// フラット ID 系の階層は `VirtualPath` 自身が持つ（`to_path_buf()` は末尾 ID しか返さない、
/// #1164）ため、祖先を扱うテストは必ずこの形で組み立てる。
pub(crate) fn gd_path(segments: &[(&str, &str)]) -> VirtualPath {
    VirtualPath::GoogleDrive {
        segments: segments
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect(),
    }
}

/// `try_exists` の呼び出しを記録し、`missing` に載せたパスだけ `Ok(false)` を返すテスト用 FS
/// （#1310。消滅判定が `get_item` ではなく `try_exists` を叩くようになった #2164 で観測点も移した。
/// `exists` は `try_exists` へ委譲するので同じ観測点に乗り、ゲートでも止まる）。
///
/// 存在確認は背景スレッドで走るので、「確かめたかどうか」は戻り値では観測できない。観測の向きで
/// 手段を分ける:
///
/// - **確かめたこと**は呼び出しをチャネルへ流し、[`next_probe`] で**待ち合わせて**見る
///   （sleep で待つと遅い環境で flaky になる）。
/// - **確かめていないこと**はチャネルでは見られない。「まだ届いていない」と「来ない」を
///   区別できないため、`gate` を握ってワーカーを止め、引換券
///   （[`folder_existence::is_in_flight`]）で見る。
///
/// [`folder_existence::is_in_flight`]: super::folder_existence::is_in_flight
pub(crate) struct ProbingFileSystem {
    calls: std::sync::Mutex<std::sync::mpsc::Sender<Probe>>,
    missing: Vec<String>,
    /// 握られている間 `try_exists` を待たせるゲート。
    gate: Arc<std::sync::Mutex<()>>,
}

/// [`ProbingFileSystem`] が受けた 1 件の存在確認。
///
/// `thread` を運ぶのは「**UI スレッドで確かめていない**」を実測するため。呼び出しの有無や
/// 順序だけを見ていると、判定を同期で走らせる実装（#1198 / #1206 で潰した禁じ手）が緑のまま
/// 通る——結果の適用は `post_app_message` 越しで、テストの `HWND` は null だから何も起きず、
/// 状態の差として現れない。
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
        // ゲートが握られている間は進まない（確認が起きたかを引換券で見るため）。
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

/// 存在確認を止めておくためのゲート。テスト側で `lock()` を握っている間、
/// [`ProbingFileSystem::try_exists`] は進まない。
pub(crate) type ProbeGate = Arc<std::sync::Mutex<()>>;

/// [`ProbingFileSystem`] と、その `try_exists` 呼び出しを受け取る側、そしてゲートを作る。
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

/// ワーカーが投げた存在確認を 1 件受け取る。届かなければタイムアウトで落ちる。
pub(crate) fn next_probe(rx: &std::sync::mpsc::Receiver<Probe>) -> Probe {
    rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("ワーカーが存在確認を投げるはず")
}

/// ペイン `pane_index` の存在確認が進行中か（引換券が立っているか）。
pub(crate) fn existence_probe_in_flight(state: &WindowState, pane_index: usize) -> bool {
    super::folder_existence::is_in_flight(&state.ui.folder_existence, pane_index)
}

/// ペイン `pane_index` の「起こせなかった確認要求」が覚えられているか（#1310 レビュー P2）。
pub(crate) fn existence_probe_pending(state: &WindowState, pane_index: usize) -> bool {
    super::folder_existence::is_pending(&state.ui.folder_existence, pane_index)
}

/// 存在確認の引換券を**テストが握る**（＝そのペインの確認が進行中の状態を作る）。
///
/// ワーカーを起こさずに「進行中」を作れるので、後から来る確認要求が弾かれる経路を競合なしに
/// 再現できる。返り値を落とすと印が下りる。
pub(crate) fn hold_existence_ticket(state: &WindowState, pane_index: usize) -> impl Drop + use<> {
    let mut held = None;
    super::folder_existence::begin_probe(&state.ui.folder_existence, pane_index, |t| {
        held = Some(t);
    });
    held.expect("確認が進行中でなければ引換券は取れる")
}

/// ペイン 0 を Google Drive の `segments` 表示にし、`fs` を現在の FS に据える。
/// あわせてルーターの `gdrive://` 解決先も同じ FS にする（実機のログイン済み状態に相当）。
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

// ─── メタデータ全件走査（#1385）の検証用 ────────────────────────────────────

/// メタデータ走査の解決器と完了通知先を兼ねる観測用の差し替え。
///
/// 実 `JobManager` に載せて走らせる（Win32 のプロパティストアは呼ばない）。解決した名前を順に記録し、
/// 値は名前から決める（`titles` に無い名前は値なし）。`gated` なら `open_gate` まで最初の項目で
/// 待つ——走査が**飛行中**の状態を作り、その間に一覧の差し替え・タブ閉鎖を起こすため。
/// 通知は届いた完了をそのまま溜める（本番は `AppMessage::MetadataScanned` で運ぶ）。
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

    /// 待たせていた走査を進める。
    pub(crate) fn open_gate(&self) {
        if let Some((open, cv)) = &self.gate {
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    /// 走査が `count` 件目の項目の解決に入るまで待つ（上限は共通の `tests::wait::until`）。ゲートで止めた走査を取り消す
    /// テストは、ジョブが**実際に走り出してから**取り消す——キューにいる間に取り消すと、最初の項目すら
    /// 読まれず「取り消し後は読まない」を区別できない。
    pub(crate) fn wait_until_asked(&self, count: usize) {
        crate::tests::wait::until(
            || self.asked.lock().unwrap().len() >= count,
            "走査の走り出し",
        );
    }

    /// これまでに解決を頼まれた名前（頼まれた順）。
    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// 溜まった完了通知を取り出す。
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
        assert_eq!(kind, RoleKind::Metadata, "走査は Metadata だけを頼む");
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

/// 実 `JobManager` と [`ScanProbe`] を据え、走査の投入と完了を観測できる状態にする。
pub(crate) fn attach_scan_probe(state: &mut WindowState, probe: &Arc<ScanProbe>) {
    enable_role_resolve_jobs(state);
    state.services.metadata_resolver = probe.clone();
    state.services.metadata_scan_notifier = probe.clone();
}

/// 走らせた背景ジョブがすべて終わるまで待つ（上限は共通の `tests::wait::until`）。ジョブは registry から外れた後に完了を
/// 告げるので、空になった時点で通知は出揃っている。固定 sleep ではなく状態で待つ。
pub(crate) fn wait_until_jobs_idle(state: &WindowState) {
    let jm = state.services.job_manager.as_ref().expect("JobManager");
    crate::tests::wait::until(|| jm.list_jobs().is_empty(), "背景ジョブの完了");
}
