use super::layout_state::{LayoutState, sanitize_splitter_pos};
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::state::{UIState, WindowServices, WindowState};
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::auth_services::AuthServices;
use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::domain::config::AppConfig;

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::Pane;
use crate::presentation::constants::layout;
use crate::presentation::theme::Theme;
use std::sync::Arc;
use windows::Win32::Graphics::Gdi::DeleteObject;

// Constant for the second List View ID
// Duplicate definition removed

/// アイテム状態オーバーレイ（#479）の提供元を組む。**登録順が優先順**で、同じ隅を要求した
/// ときは先に登録した方が勝つ。
///
/// 設定でバッジを切っているときも登録自体は行う（走査を起こすかどうかは
/// `OverlayBadgeState::is_active` が握る）。起動後に設定を有効へ変えたときに、登録が無いせいで
/// 再起動まで出ない、という形にしないため。
fn build_overlay_providers() -> crate::application::overlay_provider::OverlayProviderRegistry {
    let mut registry = crate::application::overlay_provider::OverlayProviderRegistry::new();
    registry.register(Arc::new(
        crate::infrastructure::overlay::git_status::GitStatusProvider::new(),
    ));
    registry
}

impl Drop for UIState {
    fn drop(&mut self) {
        if let Some(h_font) = self.theme_state.h_font {
            unsafe {
                let _ = DeleteObject(h_font.into());
            }
        }
        if let Some(ui_font) = self.theme_state.ui_font {
            unsafe {
                let _ = DeleteObject(ui_font.into());
            }
        }
        if let Some(caption_font) = self.theme_state.caption_font {
            unsafe {
                let _ = DeleteObject(caption_font.into());
            }
        }
    }
}

impl WindowState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &AppConfig,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        sharepoint_fs: Option<Arc<dyn FileSystem>>,
        history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        config_store: Arc<dyn crate::domain::config::ConfigStore>,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
        archive_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
        archive_password: Arc<crate::application::archive_password::ArchivePassword>,
        notifier: Arc<dyn crate::application::job_manager::FileOperationNotifier>,
        list_directory_notifier: Arc<dyn crate::application::job_manager::ListDirectoryNotifier>,
        tree_expansion_notifier: Arc<dyn crate::application::job_manager::TreeExpansionNotifier>,
        role_resolved_notifier: Arc<dyn crate::application::job_manager::RoleResolvedNotifier>,
        sort_done_notifier: Arc<dyn crate::application::job_manager::SortDoneNotifier>,
        preview_ready_notifier: Arc<dyn crate::application::job_manager::PreviewReadyNotifier>,
        shortcut_resolved_notifier: Arc<
            dyn crate::application::job_manager::ShortcutResolvedNotifier,
        >,
        duplicate_name_resolved_notifier: Arc<
            dyn crate::application::job_manager::DuplicateNameResolvedNotifier,
        >,
        folder_size_notifier: Arc<dyn crate::application::job_manager::FolderSizeNotifier>,
        auth_services: Arc<AuthServices>,
        onedrive_business_fs: Option<Arc<dyn FileSystem>>,
        onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
        google_drive_fs: Option<Arc<dyn FileSystem>>,
        dropbox_fs: Option<Arc<dyn FileSystem>>,
        box_fs: Option<Arc<dyn FileSystem>>,
    ) -> Self {
        // 起動時に復元した各クラウド FS を 1 つの共有ホルダーへ投入する。
        // 以降、全ペイン/タブのルーターとツリービュー等がこの単一インスタンスを共有し、
        // 同一アカウントはどこからでも同じ Arc に解決される（Arc::ptr_eq が同一性判定軸になる）。
        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        cloud_fs.set_sharepoint(sharepoint_fs);
        cloud_fs.set_onedrive_business(onedrive_business_fs);
        cloud_fs.set_onedrive_personal(onedrive_personal_fs);
        cloud_fs.set_google_drive(google_drive_fs);
        cloud_fs.set_dropbox(dropbox_fs);
        cloud_fs.set_box_storage(box_fs);
        // SharePoint トップ／サイトノードの ListView 合成リスティング（#609）で配下の
        // サイト/ライブラリを列挙するため、登録フォルダー管理を共有ホルダーへ投入する。
        cloud_fs.set_registered_folder_manager(registered_folder_manager.clone());
        // クラウドセクション（cloud://）の ListView 合成リスティング（#656）で有効
        // サービスを判定するため、設定ストアを共有ホルダーへ投入する。
        cloud_fs.set_config_store(config_store.clone());
        // 「ピン留め」セクション（pinned://）の ListView/ツリー合成リスティング（#657）で
        // ピン一覧を列挙するため、ピン管理を生成・初期化して共有ホルダーへ投入する。config に
        // pinned_folders が無ければ既定セット（デスクトップ/ダウンロード/ドキュメント）を seed
        // する（seed 結果は次回保存時に config へ書き出され、以後は再 seed しない）。
        let pinned_folder_manager =
            Arc::new(crate::application::pinned_folder_manager::PinnedFolderManager::new());
        pinned_folder_manager.load_state_or_seed(
            config.pinned_folders.as_deref(),
            crate::infrastructure::pinned_root_filesystem::default_pinned_paths(),
        );
        cloud_fs.set_pinned_folder_manager(pinned_folder_manager);

        // ファイルタグ（#1317）。`config.toml` とは別ファイル（`tags.toml`）から読み込む。
        // 読めなかった原本は最初の保存より前に退避しておく——空のタグ集合を書き戻すと、
        // 手で付けたタグを取り戻す方法が無くなる（#1290 と同じ順序）。
        let tag_repository = Arc::new(crate::infrastructure::tag_repository::TagRepository::new(
            crate::infrastructure::app_paths::tags_file(),
        ));
        let (tag_snapshot, tag_failure) = tag_repository.load();
        tag_repository.preserve_if_unreadable(tag_failure);
        let tag_manager = Arc::new(crate::application::tag_manager::TagManager::new());
        tag_manager.load_state(tag_snapshot);
        // 「タグ」セクション（`tag://`）と横断集約（`tag://{id}`, #1318）が同じ付与表を見る
        // ように、表示側（`TagState`）へ渡す**前に**共有ホルダーへも投入する。別の実体を
        // 持たせると、付け外しが集約ビューへ反映されないまま行のバッジだけが変わる。
        cloud_fs.set_tag_manager(tag_manager.clone());
        let tag_state = crate::presentation::itemviews::tag_badges::TagState::new(tag_manager);

        // SFTP（sftp://）接続の共有ホルダー。専用 tokio ランタイム・known_hosts・接続キャッシュを
        // 全ペイン/タブで共有する（クラウドの cloud_fs に相当）。ランタイムは初回の sftp:// 使用時に
        // 遅延生成されるため、sftp を使わない起動ではスレッドを立てない。
        let sftp_connections =
            Arc::new(crate::infrastructure::sftp_filesystem::SftpConnections::new());

        // FTP/FTPS（ftp:// / ftps://）接続の共有ホルダー。証明書 TOFU ストア・接続キャッシュを
        // 全ペイン/タブで共有する。suppaftp は同期のため専用ランタイムは持たない。
        let ftp_connections =
            Arc::new(crate::infrastructure::ftp_filesystem::FtpConnections::new());

        // WebDAV（webdav:// / davs://）接続の共有ホルダー。証明書 TOFU ストア・接続キャッシュを
        // 全ペイン/タブで共有する。HTTP のため接続プールは reqwest 内部に委ねる。
        let webdav_connections =
            Arc::new(crate::infrastructure::webdav_filesystem::WebDavConnections::new());
        let s3_connections = Arc::new(crate::infrastructure::s3_filesystem::S3Connections::new());

        // ... (existing pane initialization logic)
        // 復元パスの足切りは `Path::exists()` を使わない (#1198)。前回終了時がネットワーク
        // ドライブだと `CreateFileW` が数十秒返らず、ウィンドウが出るまで固まる（実測 20 秒超）。
        let start_path = config
            .window
            .left_pane_path
            .clone()
            .map(std::path::PathBuf::from)
            .filter(|p| crate::presentation::utils::path_probably_exists(p))
            .unwrap_or_else(|| std::path::PathBuf::from("C:\\"));

        let pane = if let Some(tabs) = &config.window.left_tabs
            && !tabs.is_empty()
        {
            let mut p = Pane::new(
                VirtualPath::from_string(&tabs[0]),
                fs.clone(),
                shell_fs.clone(),
                cloud_fs.clone(),
                auth_services.clone(),
                sftp_connections.clone(),
                ftp_connections.clone(),
                webdav_connections.clone(),
                s3_connections.clone(),
                factory.clone_box(),
                providers.clone(),
            );

            for path_str in tabs.iter().skip(1) {
                p.add_tab(VirtualPath::from_string(path_str));
            }

            if let Some(index) = config.window.left_active_tab_index
                && index < p.tabs.len()
            {
                p.active_tab_index = index;
            }
            p
        } else {
            Pane::new(
                VirtualPath::from_physical(start_path.clone()),
                fs.clone(),
                shell_fs.clone(),
                cloud_fs.clone(),
                auth_services.clone(),
                sftp_connections.clone(),
                ftp_connections.clone(),
                webdav_connections.clone(),
                s3_connections.clone(),
                factory.clone_box(),
                providers.clone(),
            )
        };

        let mut pane_manager = PaneManager::new(pane);

        if config.window.is_dual_pane {
            // 左ペインと同じ理由で `Path::exists()` は使わない (#1198)。
            let start_path2 = config
                .window
                .right_pane_path
                .clone()
                .map(std::path::PathBuf::from)
                .filter(|p| crate::presentation::utils::path_probably_exists(p))
                .unwrap_or_else(|| std::path::PathBuf::from("C:\\"));

            let pane2 = if let Some(tabs) = &config.window.right_tabs
                && !tabs.is_empty()
            {
                let mut p = Pane::new(
                    VirtualPath::from_string(&tabs[0]),
                    fs.clone(),
                    shell_fs.clone(),
                    cloud_fs.clone(),
                    auth_services.clone(),
                    sftp_connections.clone(),
                    ftp_connections.clone(),
                    webdav_connections.clone(),
                    s3_connections.clone(),
                    factory.clone_box(),
                    providers.clone(),
                );
                for path_str in tabs.iter().skip(1) {
                    p.add_tab(VirtualPath::from_string(path_str));
                }
                if let Some(index) = config.window.right_active_tab_index
                    && index < p.tabs.len()
                {
                    p.active_tab_index = index;
                }
                p
            } else {
                Pane::new(
                    VirtualPath::from_physical(start_path2),
                    fs.clone(),
                    shell_fs.clone(),
                    cloud_fs.clone(),
                    auth_services.clone(),
                    sftp_connections.clone(),
                    ftp_connections.clone(),
                    webdav_connections.clone(),
                    s3_connections.clone(),
                    factory.clone_box(),
                    providers.clone(),
                )
            };
            pane_manager.panes.push(pane2);
        }

        // 分割比はいずれも**ドラッグと同じ範囲へ丸めてから**載せる（#1420）。既定値は
        // `LayoutState::default()` から取り、ここへ数値を書かない（起動時とテストで別の値に
        // なる事故を避ける。#1420 以前はツリー幅がまさにその状態だった）。
        let layout_defaults = LayoutState::default();
        let layout_state = LayoutState {
            pane_splitter_pos: sanitize_splitter_pos(
                config.window.splitter_pos,
                layout_defaults.pane_splitter_pos,
                layout::PANE_SPLITTER_MIN,
                layout::PANE_SPLITTER_MAX,
            ),
            tree_splitter_pos: sanitize_splitter_pos(
                config.window.tree_splitter_pos,
                layout_defaults.tree_splitter_pos,
                layout::TREE_SPLITTER_MIN,
                layout::TREE_SPLITTER_MAX,
            ),
            show_tree_view: config.window.show_tree_view,
            // ツールバー / ステータスバーの表示状態（#1505）。
            show_toolbar: config.window.show_toolbar,
            show_status_bar: config.window.show_status_bar,
            // プレビューペイン（#796）の表示状態/幅を config から復元する。幅が未設定なら既定を使う。
            preview_visible: config.window.preview_visible,
            preview_width_px: config
                .window
                .preview_width
                .unwrap_or(layout_defaults.preview_width_px),
            ..Default::default()
        };

        let mut theme_state = ThemeState::new(Theme::new(&config.theme));
        theme_state.language = config.language.clone();

        let tree_view_state = TreeViewState::new(fs.clone());
        let ui_components = UIComponents {
            // 「上へ」でまずフィルターを解除するか（#1442）。設定変更時は `on_settings_changed`
            // が同じ値を写し直す。
            filter_clear_on_go_up: config.filter_clear_on_go_up(),
            ..Default::default()
        };
        let search_state = SearchState::default();

        // migemo 辞書（#864）。読み込みは背景スレッドなのでここでは戻りを待たない。
        // 読み終わるまでインクリメンタルサーチは従来の ASCII 前方一致で動く。
        let migemo = super::migemo_state::MigemoState::default();
        let migemo_config = config.migemo.clone().unwrap_or_default();
        migemo.apply_config(
            migemo_config.is_enabled(),
            migemo_config.dict_path.as_ref().map(std::path::Path::new),
        );

        // アイコン取得のチューニング（#1374）。UI スレッド側（`ui.icons`）と背景の解決器
        // （`role_resolver` / `thumbnail_resolver`）へ同じ値を配る。複製はタイムアウト由来の
        // 簡易化を共有するので、どちらが先に遅い共有を踏んでも他方が即座に従う。
        let icon_tuning = crate::application::icon_tuning::IconTuning::from_config(
            config,
            Arc::new(crate::infrastructure::network_path::Win32NetworkPathProbe),
        );

        let ui = UIState {
            pane_manager,
            tree_view_state,
            layout_state,
            ui_components,
            theme_state,
            // The following lines are syntactically incorrect for struct initialization.
            // Assuming the intent was to remove `search_state` or add error handling elsewhere,
            // but the provided snippet directly replaces `search_state` with invalid syntax.
            // To maintain syntactic correctness, `search_state` is kept as it was.
            // If the intent was to remove `search_state`, please provide a snippet that
            // correctly removes it or replaces it with a valid field.
            search_state,
            migemo,
            disk_space: Default::default(),
            home_load: Default::default(),
            folder_existence: Default::default(),
            fs_event_stat: Default::default(),
            main_window: None,
            processing_tasks_count: 0,
            progress_dialog: None,
            progress_dialog_job: None,
            progress_dialog_shown: false,
            progress_rate: Default::default(),
            current_op_label: None,
            pending_op_labels: Default::default(),
            pending_apply_view_props: Default::default(),
            pending_folder_sync: Default::default(),
            pending_file_verify: Default::default(),
            folder_size: None,
            pending_duplicate_scan: Default::default(),
            pending_paste_move: Default::default(),
            pending_paste_temp: Default::default(),
            pending_move_into_new_dir: Default::default(),
            pending_enter_created_dir: Default::default(),
            last_focused_hwnd: None,
            toast_manager: None,
            roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
            panels: vec![
                Box::new(crate::presentation::panels::AddressBarPanel::new()),
                Box::new(crate::presentation::panels::TreeViewPanel::new()),
            ],
            dir_watchers: Vec::new(),
            // 自動更新のチューニング（#1375）。設定変更時は `on_settings_changed` が
            // `apply_config` で取り込み直し、変わっていれば監視を張り直す。
            watch: super::watch_state::WatchState::new(config),
            icons: icon_tuning.clone(),
            tree_watch: Default::default(),
            undo: Default::default(),
            active_shell_menu: None,
            clipboard: Default::default(),
            file_colors: Default::default(),
            overlay_badges: Default::default(),
            overlay_scan: Default::default(),
            tags: tag_state,
            in_flight_shortcut: None,
            in_flight_duplicate_name: None,
            frozen_drag_source: None,
        };

        let services = WindowServices {
            job_manager: None,
            auth_services,
            history_manager,
            registered_folder_manager,
            config_repository: Some(config_store),
            tag_repository: Some(tag_repository),
            file_system: fs,
            shell_fs,
            cloud_fs,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            file_operation_notifier: notifier,
            list_directory_notifier,
            tree_expansion_notifier,
            role_resolved_notifier,
            sort_done_notifier,
            preview_ready_notifier,
            shortcut_resolved_notifier,
            duplicate_name_resolved_notifier,
            folder_size_notifier,
            role_resolver: Arc::new(
                crate::infrastructure::system_icon::DefaultRoleResolver::new(icon_tuning.clone()),
            ),
            thumbnail_resolver: Arc::new(
                crate::infrastructure::thumbnail::ThumbnailResolver::with_tuning(icon_tuning),
            ),
            sync_status_resolver: Arc::new(crate::infrastructure::sync_status::SyncStatusResolver),
            overlay_providers: Arc::new(build_overlay_providers()),
            preview_resolver: Arc::new(
                crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
            ),
            shortcut_resolver: Arc::new(crate::infrastructure::shortcut::NativeShortcutResolver),
            archive_factory: factory,
            archive_providers: providers,
            archive_encoding,
            archive_password,
            dialog_service: Arc::new(crate::presentation::dialogs::service::WindowsDialogService),
            view_factory: Arc::new(
                crate::presentation::components::view_factory::WindowsViewFactory,
            ),
            jump_list_publisher: Arc::new(
                crate::infrastructure::jump_list::NativeJumpListPublisher::new(),
            ),
            published_jump_list: None,
            jump_list_recent_enabled: config.jump_list_recent_enabled(),
        };

        WindowState { ui, services }
    }
}
