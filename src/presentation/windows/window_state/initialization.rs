use super::layout_state::{LayoutState, sanitize_splitter_pos};
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::startup_tabs::{
    PaneSide, StartupTab, StartupTabs, WindowOpen, resolve_startup_folder, startup_tabs,
};
use super::state::{UIState, WindowNotifiers, WindowServices, WindowState};
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::auth_services::AuthServices;
use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::domain::config::{AppConfig, StartupLocation};
use crate::presentation::components::pane::Pane;
use crate::presentation::constants::layout;
use crate::presentation::theme::Theme;
use std::sync::Arc;
use windows::Win32::Graphics::Gdi::DeleteObject;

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
    /// 単一窓の互換コンストラクタ。共有サービス群（[`SharedServices`]）をこの場で 1 つ組んで
    /// [`WindowState::with_shared`] へ渡す。**製品は使わない**（`main` が組んだ共有群を全窓で
    /// 使う）——残してあるのはテストが 1 窓ぶんの状態を組む口として。
    ///
    /// [`SharedServices`]: crate::presentation::windows::shared_services::SharedServices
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
        google_export_formats: crate::domain::google_export::ExportFormatCell,
        onedrive_business_fs: Option<Arc<dyn FileSystem>>,
        onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
        google_drive_fs: Option<Arc<dyn FileSystem>>,
        dropbox_fs: Option<Arc<dyn FileSystem>>,
        box_fs: Option<Arc<dyn FileSystem>>,
    ) -> Self {
        use crate::presentation::windows::shared_services::{CloudSeeds, SharedServices};
        let shared = Arc::new(SharedServices::new(
            config,
            fs,
            shell_fs,
            history_manager,
            registered_folder_manager,
            config_store,
            factory,
            providers,
            archive_encoding,
            archive_password,
            auth_services,
            google_export_formats,
            CloudSeeds {
                sharepoint: sharepoint_fs,
                onedrive_business: onedrive_business_fs,
                onedrive_personal: onedrive_personal_fs,
                google_drive: google_drive_fs,
                dropbox: dropbox_fs,
                box_storage: box_fs,
                // 互換コンストラクタ（テスト専用）は pCloud の復元済み FS を受け取らない。
                ..CloudSeeds::default()
            },
        ));
        let notifiers = WindowNotifiers {
            file_operation: notifier,
            list_directory: list_directory_notifier,
            tree_expansion: tree_expansion_notifier,
            role_resolved: role_resolved_notifier,
            sort_done: sort_done_notifier,
            preview_ready: preview_ready_notifier,
            shortcut_resolved: shortcut_resolved_notifier,
            duplicate_name_resolved: duplicate_name_resolved_notifier,
            folder_size: folder_size_notifier,
            // 互換コンストラクタはテスト専用で、完了通知を窓へ運ぶ必要が無い。
            metadata_scan: Arc::new(crate::application::job_manager::NoopMetadataScanNotifier),
            info_metadata: Arc::new(crate::application::job_manager::NoopInfoMetadataNotifier),
        };
        Self::with_shared(config, shared, notifiers, WindowOpen::Startup)
    }

    /// 窓 1 枚ぶんの状態を、プロセス共有のサービス群から組む（#798）。
    ///
    /// ここで**新しく作る**のは窓の物だけ（ペイン・ツリー・レイアウト・テーマ・監視・Undo …）。
    /// クラウド FS 保管庫・タグ・接続保管庫は `shared` から `Arc` を複製するだけで、2 枚目の
    /// 窓を建てても `tags.toml` を読み直したり SFTP へ繋ぎ直したりしない。
    pub fn with_shared(
        config: &AppConfig,
        shared: Arc<crate::presentation::windows::shared_services::SharedServices>,
        notifiers: WindowNotifiers,
        open: WindowOpen,
    ) -> Self {
        let fs = shared.file_system.clone();
        let shell_fs = shared.shell_fs.clone();
        let cloud_fs = shared.cloud_fs.clone();
        let auth_services = shared.auth_services.clone();
        let sftp_connections = shared.sftp_connections.clone();
        let ftp_connections = shared.ftp_connections.clone();
        let webdav_connections = shared.webdav_connections.clone();
        let s3_connections = shared.s3_connections.clone();
        let seafile_connections = shared.seafile_connections.clone();
        let mega_connections = shared.mega_connections.clone();
        let wpd_devices = shared.wpd_devices.clone();
        let factory = shared.archive_factory.clone_box();
        let providers = shared.archive_providers.clone();
        // 「タグ」セクションと同じ付与表を見る表示側（`TagState`）。別の実体を持たせると、
        // 付け外しが集約ビューへ反映されないまま行のバッジだけが変わる。
        let tag_state = crate::presentation::itemviews::tag_badges::TagState::new(
            cloud_fs
                .tag_manager()
                .expect("SharedServices always seeds the tag manager"),
        );

        // 起動時に各ペインが開く場所は `startup_tabs` が config だけから決める（#1472）。
        // 「前回のセッションを復元 / 固定フォルダー / ホーム」の分岐と、復元パスの足切りに
        // `Path::exists()` を使わない理由（#1198。前回終了時がネットワークドライブだと
        // `CreateFileW` が数十秒返らず、ウィンドウが出るまで固まる）はそちらに書いてある。
        let make_pane = |start: &StartupTabs| {
            let mut p = Pane::new(
                start.tabs[0].path.clone(),
                fs.clone(),
                shell_fs.clone(),
                cloud_fs.clone(),
                auth_services.clone(),
                sftp_connections.clone(),
                ftp_connections.clone(),
                webdav_connections.clone(),
                s3_connections.clone(),
                seafile_connections.clone(),
                mega_connections.clone(),
                wpd_devices.clone(),
                factory.clone_box(),
                providers.clone(),
                shared.tab_decoration_manager.clone(),
            );
            p.active_tab_mut().attrs = start.tabs[0].attrs;
            for tab in start.tabs.iter().skip(1) {
                let index = p.add_tab(tab.path.clone());
                if let Some(t) = p.tabs.get_mut(index) {
                    t.attrs = tab.attrs;
                }
            }
            // 帯（タブバー）はこの時点でまだ無い。ロック（#1395）は帯を付けたときの
            // `Pane::sync_tabs` が属性ごと押し込む（`main_window_initializer`）。
            // `startup_tabs` が範囲内へ丸め済み（タブ数はここで変わらない）。
            // **`set_active_tab_index` ではなく復元用を使う**（#1992）。`Pane::new` が
            // 先頭タブを履歴に積むが、ここでは先頭タブは画面に出ないまま差し替わるので、
            // 残すと「直前にアクティブだったタブ」が未表示のタブを指す。
            p.restore_active_tab_index(start.active_index);
            p
        };

        let build_pane = |side: PaneSide| {
            let start = startup_tabs(config, side, &|p| {
                startup_path_probe(
                    p,
                    crate::infrastructure::network_path::is_network_path(p),
                    crate::presentation::utils::path_probably_exists,
                )
            });
            let pane = make_pane(&start);
            // 固定フォルダーは利用者の自由入力なので、書庫を「その場所」として解釈し直す
            // （#1212 のアドレスバーと同じ規則）。**実体として書庫か**を答えられるのは
            // ルーターだけで、ルーターはペインを組んで初めて手に入る——だから生のパスで
            // 一度組み、綴りが変わったときだけ組み直す。ここを飛ばすと `C:\a.zip` を指定した
            // 起動が「ファイルをディレクトリとして列挙」で必ず失敗する。
            if !matches!(config.startup_location(), StartupLocation::Folder(_)) {
                return pane;
            }
            let raw = &start.tabs[0];
            let resolved = resolve_startup_folder(raw.path.clone(), |p| {
                pane.active_tab().navigator.is_archive_file(p)
            });
            if resolved == raw.path {
                return pane;
            }
            make_pane(&StartupTabs::single(resolved))
        };

        // 左ペインだけは開く場所が先に決まっていることがある（#798: 「新しいウィンドウ」と
        // `--new-window <path>`）。そのときは config の起動時の判断を通さない——復元モードで
        // 前回セッションのタブ列が新しい窓へ複製される。右ペインは常に config の判断で組む。
        let left = match &open {
            WindowOpen::Startup => build_pane(PaneSide::Left),
            WindowOpen::Tabs(tabs) => {
                // 固定フォルダーと同じく、書庫を「その場所」として解釈し直す（argv の
                // `--new-window C:\a.zip` は生の物理パスで届く）。判定にはルーターが要るので
                // 一度組んでから、綴りが変わったときだけ組み直す（`build_pane` と同じ形）。
                let pane = make_pane(tabs);
                let resolved: Vec<_> = tabs
                    .tabs
                    .iter()
                    .map(|raw| {
                        let path = resolve_startup_folder(raw.path.clone(), |p| {
                            pane.active_tab().navigator.is_archive_file(p)
                        });
                        StartupTab {
                            path,
                            attrs: raw.attrs,
                        }
                    })
                    .collect();
                if resolved == tabs.tabs {
                    pane
                } else {
                    make_pane(&StartupTabs {
                        tabs: resolved,
                        active_index: tabs.active_index,
                    })
                }
            }
        };
        let mut pane_manager = PaneManager::new(left);

        if config.window.is_dual_pane {
            pane_manager.panes.push(build_pane(PaneSide::Right));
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
            show_folder_bar: config.window.show_folder_bar,
            show_status_bar: config.window.show_status_bar,
            // プレビューペイン（#796）の表示状態/幅を config から復元する。幅が未設定なら既定を使う。
            preview_visible: config.window.preview_visible,
            // フローティングプレビュー（#1443）。矩形は x/y/width/height から RECT へ戻す。
            preview_floating: config.window.preview_floating,
            preview_window_topmost: config.window.preview_window_topmost,
            preview_window_bounds: config.window.preview_window_bounds.map(|b| {
                windows::Win32::Foundation::RECT {
                    left: b.x,
                    top: b.y,
                    right: b.x + b.width,
                    bottom: b.y + b.height,
                }
            }),
            preview_width_px: config
                .window
                .preview_width
                .unwrap_or(layout_defaults.preview_width_px),
            side_pane_tab: config.window.side_pane_tab,
            // 自動読み込みの除外（#1471）。設定変更時は `PreviewController::apply_config` が組み直す。
            preview_exclusion: crate::application::preview_exclusion::PreviewExclusion::from_config(
                config,
            ),
            ..Default::default()
        };

        let mut theme_state = ThemeState::new(Theme::new(&config.theme));
        theme_state.language = config.language.clone();

        let tree_view_state = TreeViewState::new(fs.clone());
        let mut ui_components = UIComponents {
            // 「上へ」でまずフィルターを解除するか（#1442）。設定変更時は `on_settings_changed`
            // が同じ値を写し直す。
            filter_clear_on_go_up: config.filter_clear_on_go_up(),
            ..Default::default()
        };
        // カーソル移動の 3 トグル（#1482）。`on_settings_changed` も同じ関数で写し直す。
        ui_components.apply_cursor_navigation(config);
        let mut search_state = SearchState::default();
        search_state.set_match_mode(
            crate::application::incremental_matcher::IncrementalMatchMode::from_config(
                config.incremental_search.as_ref(),
            ),
        );

        // migemo 辞書（#864）。読み込みは背景スレッドなのでここでは戻りを待たない。
        // 読み終わるまでインクリメンタルサーチは従来の ASCII 前方一致で動く。
        let migemo = super::migemo_state::MigemoState::default();
        let migemo_config = config.migemo.clone().unwrap_or_default();
        migemo.apply_config(
            migemo_config.is_enabled(),
            migemo_config.dict_path.as_ref().map(std::path::Path::new),
        );

        // ネットワーク到達性プローブの予算（#1376）。列挙の前に読まれるので起動時に張る。
        crate::infrastructure::network_reachability::set_timeout_ms(
            config.network_reachability_timeout_ms(),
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
            search_state,
            pending_prefix: Default::default(),
            migemo,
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
            panels: vec![
                Box::new(crate::presentation::panels::AddressBarPanel::new()),
                Box::new(crate::presentation::panels::TreeViewPanel::new()),
            ],
            dir_watchers: Vec::new(),
            search_watchers: Vec::new(),
            // 自動更新のチューニング（#1375）。設定変更時は `on_settings_changed` が
            // `apply_config` で取り込み直し、変わっていれば監視を張り直す。
            watch: super::watch_state::WatchState::new(config),
            nav_sync: None,
            // 常時非表示パターン（#1457）。設定変更時は `on_settings_changed` が
            // `apply_config` で取り込み直し、変わっていれば全ペイン再列挙＋ツリー取り直し。
            global_hide: super::global_hide_state::GlobalHideState::new(config),
            // 自然順・常時オートフィットの反映済みの値（#2384）。一覧・ツリーのモデルは構築時の
            // 旗で作られるので、窓を作った時点の旗を起点にする。設定 OK はこの値との差分で反映する。
            applied_view: super::applied_view_settings::AppliedViewSettings::from_current_flags(),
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
            pinned_drag_source: None,
            mark_memory: None,
        };

        let services = WindowServices {
            job_manager: None,
            auth_services,
            history_manager: shared.history_manager.clone(),
            registered_folder_manager: shared.registered_folder_manager.clone(),
            tab_decoration_manager: shared.tab_decoration_manager.clone(),
            config_repository: Some(shared.config_store.clone()),
            tag_repository: Some(shared.tag_repository.clone()),
            tab_set_repository: Some(shared.tab_set_repository.clone()),
            folder_size_cache: Some(shared.folder_size_cache.clone()),
            folder_size_cache_repository: Some(shared.folder_size_cache_repository.clone()),
            file_system: fs,
            shell_fs,
            cloud_fs,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            file_operation_notifier: notifiers.file_operation,
            list_directory_notifier: notifiers.list_directory,
            tree_expansion_notifier: notifiers.tree_expansion,
            role_resolved_notifier: notifiers.role_resolved,
            sort_done_notifier: notifiers.sort_done,
            preview_ready_notifier: notifiers.preview_ready,
            shortcut_resolved_notifier: notifiers.shortcut_resolved,
            duplicate_name_resolved_notifier: notifiers.duplicate_name_resolved,
            folder_size_notifier: notifiers.folder_size,
            metadata_scan_notifier: notifiers.metadata_scan,
            info_metadata_notifier: notifiers.info_metadata,
            role_resolver: Arc::new(
                crate::infrastructure::system_icon::DefaultRoleResolver::new(icon_tuning.clone()),
            ),
            thumbnail_resolver: Arc::new(
                crate::infrastructure::thumbnail::ThumbnailResolver::with_tuning(icon_tuning),
            ),
            sync_status_resolver: Arc::new(crate::infrastructure::sync_status::SyncStatusResolver),
            zone_id_resolver: Arc::new(crate::infrastructure::zone_identifier::ZoneIdResolver),
            metadata_resolver: Arc::new(crate::infrastructure::item_metadata::MetadataResolver),
            overlay_providers: Arc::new(build_overlay_providers()),
            preview_resolver: Arc::new(
                crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
            ),
            shortcut_resolver: Arc::new(crate::infrastructure::shortcut::NativeShortcutResolver),
            archive_factory: factory,
            archive_providers: providers,
            archive_encoding: shared.archive_encoding.clone(),
            archive_password: shared.archive_password.clone(),
            dialog_service: Arc::new(crate::presentation::dialogs::service::WindowsDialogService),
            view_factory: Arc::new(
                crate::presentation::components::view_factory::WindowsViewFactory,
            ),
            jump_list_publisher: Arc::new(
                crate::infrastructure::jump_list::NativeJumpListPublisher::new(),
            ),
            published_jump_list: None,
            jump_list_recent_enabled: config.jump_list_recent_enabled(),
            shared: Some(shared),
        };

        WindowState { ui, services }
    }
}

/// `startup_tabs` へ渡す存在確認（#1376）。ネットワークパスは確かめずに「在る」を返す。
///
/// 存在確認は `guarded_start_path` が欠けた固定フォルダーを `C:\` へ倒すためのもので、
/// 到達不能なサーバーへ触ると窓を作る前のメインスレッドが約 21 秒止まる。ネットワーク上の
/// 欠落は、HWND 確定後の非同期列挙の失敗処理（通知・祖先フォールバック）に任せる。
fn startup_path_probe(
    path: &std::path::Path,
    is_network: bool,
    exists: impl FnOnce(&std::path::Path) -> bool,
) -> bool {
    is_network || exists(path)
}

#[cfg(test)]
mod startup_probe_tests {
    use super::startup_path_probe;
    use std::path::Path;

    /// ネットワークパスでは `exists` に触らず true、ローカルでは結果をそのまま返す。
    #[test]
    fn startup_probe_keeps_network_path() {
        assert!(startup_path_probe(Path::new(r"\\srv\share"), true, |_| {
            panic!("ネットワークパスで存在確認を呼んだ")
        }));
        assert!(startup_path_probe(Path::new(r"C:\x"), false, |_| true));
        assert!(!startup_path_probe(Path::new(r"C:\x"), false, |_| false));
    }
}
