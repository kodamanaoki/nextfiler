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

/// Builds the providers of the item state overlay (#479). **The registration order is the
/// priority order**, and when two request the same corner, the one registered first wins.
///
/// The registration itself is done even when badges are turned off in the settings (whether to
/// trigger a scan is held by `OverlayBadgeState::is_active`). This is so that, when the setting
/// is enabled after startup, it does not end up not appearing until a restart because there was
/// no registration.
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
    /// The compatibility constructor for a single window. Builds one set of shared services
    /// ([`SharedServices`]) on the spot and hands it to [`WindowState::with_shared`]. **The
    /// product does not use it** (the shared set that `main` built is used by all windows) — it
    /// is kept as an entry for tests to build the state of one window.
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
                // The compatibility constructor (test-only) does not receive a restored pCloud FS.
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
            // The compatibility constructor is test-only and has no need to carry completion
            // notifications to a window.
            metadata_scan: Arc::new(crate::application::job_manager::NoopMetadataScanNotifier),
            info_metadata: Arc::new(crate::application::job_manager::NoopInfoMetadataNotifier),
            info_links: Arc::new(crate::application::job_manager::NoopInfoLinksNotifier),
        };
        Self::with_shared(config, shared, notifiers, WindowOpen::Startup)
    }

    /// Builds the state of one window from the process-shared set of services (#798).
    ///
    /// What is **newly created** here is only the window's own (panes, tree, layout, theme,
    /// watching, Undo …). The cloud FS vault, the tags and the connection vault only have their
    /// `Arc` cloned from `shared`, so building a second window neither re-reads `tags.toml` nor
    /// reconnects to SFTP.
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
        // The display side (`TagState`) that looks at the same assignment table as the "Tag"
        // section. If it were given a separate real entity, attaching and detaching would change
        // only the badges of the rows without being reflected in the aggregated view.
        let tag_state = crate::presentation::itemviews::tag_badges::TagState::new(
            cloud_fs
                .tag_manager()
                .expect("SharedServices always seeds the tag manager"),
        );

        // The place each pane opens at startup is decided by `startup_tabs` from the config alone
        // (#1472). The branches of "restore the previous session / a fixed folder / Home", and the
        // reason `Path::exists()` is not used for the cut-off of the restored path (#1198; if the
        // last exit was on a network drive, `CreateFileW` does not return for tens of seconds and
        // the app hangs until the window appears), are written there.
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
            // A `--new-window` argument that may name a file (#3153) defers its first listing to a
            // `Settle` that asks the FS (`Tab::file_opens_parent`) — the active tab too: it is not
            // listed synchronously at startup (`apply_initial_listing` skips it), so the mark is
            // dropped by that `Settle`'s completion and does not linger into its next refresh.
            let apply = |t: &mut super::tab::Tab, tab: &StartupTab| {
                t.attrs = tab.attrs;
                if tab.file_opens_parent {
                    t.deferred_settle = true;
                    t.file_opens_parent = true;
                }
            };
            apply(p.active_tab_mut(), &start.tabs[0]);
            for tab in start.tabs.iter().skip(1) {
                let index = p.add_tab(tab.path.clone());
                if let Some(t) = p.tabs.get_mut(index) {
                    apply(t, tab);
                }
            }
            // The band (tab bar) does not exist yet at this point. The lock (#1395) is pushed in,
            // attributes included, by `Pane::sync_tabs` when the band is attached
            // (`main_window_initializer`). `startup_tabs` has already rounded into range (the
            // number of tabs does not change here). **Use the restore one, not
            // `set_active_tab_index`** (#1992). `Pane::new` pushes the first tab onto the
            // history, but here the first tab is replaced without ever appearing on screen, so
            // if it were left, "the previously active tab" would point to a tab that was never
            // displayed.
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
            let mut pane = make_pane(&start);
            // A fixed folder is free input by the user, so an archive is reinterpreted as "that
            // place" (the same rule as the address bar of #1212). Only the router can answer
            // **whether it is an archive as a real entity**, and the router is available only
            // after the pane is built — so build once with the raw path, and rebuild only when
            // the spelling changes. If this is skipped, a startup that specified `C:\a.zip`
            // always fails with "listing a file as a directory".
            if !matches!(config.startup_location(), StartupLocation::Folder(_)) {
                // The restored session (#3054). Only here: the tabs of `WindowOpen::Tabs` (built
                // by `make_pane` too) are not a restored session. A `--new-window` argument that
                // may name a file is marked in `make_pane` instead (#3153); its `Settle` registers
                // the place (address history, jump list, a SharePoint library) exactly as the tab
                // of a plain launch argument does (`open_argument_in_new_tab`), which reversed
                // the PR#3131 decision to keep those tabs a `Replace`.
                defer_background_first_listings(&mut pane);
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

        // Only for the left pane, the place to open may be decided beforehand (#798: "New Window"
        // and `--new-window <path>`). In that case the config's startup decision is not consulted
        // — in restore mode the tab list of the previous session would be duplicated into the new
        // window. The right pane is always built by the config's decision.
        let left = match &open {
            WindowOpen::Startup => build_pane(PaneSide::Left),
            WindowOpen::Tabs(tabs) => {
                // As with a fixed folder, an archive is reinterpreted as "that place" (argv's
                // `--new-window C:\a.zip` arrives as a raw physical path). The decision needs the
                // router, so build once and rebuild only when the spelling changes (the same form
                // as `build_pane`).
                let pane = make_pane(tabs);
                let resolved: Vec<_> = tabs
                    .tabs
                    .iter()
                    .map(|raw| {
                        let path = resolve_startup_folder(raw.path.clone(), |p| {
                            pane.active_tab().navigator.is_archive_file(p)
                        });
                        // An argument read as an archive's own root is a place to enter (the
                        // same rule as a fixed folder), so its tab has nothing left to ask
                        // (#3153). A path further inside (`a.zip\report.txt`) may still name a
                        // file and keeps the mark (PR#3169 review) — the second instance's
                        // `arg_to_vpath` already hands it in as `Archive` with the mark on.
                        let enters_archive_root = path != raw.path
                            && matches!(
                                &path,
                                crate::domain::virtual_path::VirtualPath::Archive {
                                    internal_path,
                                    ..
                                }
                                    if internal_path.as_os_str().is_empty()
                            );
                        let file_opens_parent = raw.file_opens_parent && !enters_archive_root;
                        StartupTab {
                            path,
                            attrs: raw.attrs,
                            file_opens_parent,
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

        // Every split ratio is loaded **after being rounded into the same range as dragging**
        // (#1420). The default values are taken from `LayoutState::default()`, and no numbers are
        // written here (to avoid the accident of startup and tests having different values; the
        // tree width was in exactly that state before #1420).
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
            // The visibility of the toolbar / status bar (#1505).
            show_toolbar: config.window.show_toolbar,
            show_folder_bar: config.window.show_folder_bar,
            show_status_bar: config.window.show_status_bar,
            // Restore the visibility/width of the preview pane (#796) from the config. If the
            // width is unset, the default is used.
            preview_visible: config.window.preview_visible,
            // The floating preview (#1443). The rectangle is turned back into a RECT from
            // x/y/width/height.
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
            // The exclusion of automatic loading (#1471). When the settings change,
            // `PreviewController::apply_config` rebuilds it.
            preview_exclusion: crate::application::preview_exclusion::PreviewExclusion::from_config(
                config,
            ),
            ..Default::default()
        };

        let mut theme_state = ThemeState::new(Theme::new(&config.theme));
        theme_state.language = config.language.clone();

        let tree_view_state = TreeViewState::new(fs.clone());
        let mut ui_components = UIComponents {
            // Whether "Go Up" first clears the filter (#1442). When the settings change,
            // `on_settings_changed` copies the same value again.
            filter_clear_on_go_up: config.filter_clear_on_go_up(),
            ..Default::default()
        };
        // The 3 toggles of cursor movement (#1482). `on_settings_changed` also copies them again
        // with the same function.
        ui_components.apply_cursor_navigation(config);
        let mut search_state = SearchState::default();
        search_state.set_match_mode(
            crate::application::incremental_matcher::IncrementalMatchMode::from_config(
                config.incremental_search.as_ref(),
            ),
        );

        // The migemo dictionary (#864). The load runs on a background thread, so the return is not
        // awaited here. Until it finishes loading, incremental search works with the conventional
        // ASCII prefix match.
        let migemo = super::migemo_state::MigemoState::default();
        let migemo_config = config.migemo.clone().unwrap_or_default();
        migemo.apply_config(
            migemo_config.is_enabled(),
            migemo_config.dict_path.as_ref().map(std::path::Path::new),
        );

        // The budget of the network reachability probe (#1376). It is read before a listing, so it
        // is set at startup.
        crate::infrastructure::network_reachability::set_timeout_ms(
            config.network_reachability_timeout_ms(),
        );

        // The tuning of icon retrieval (#1374). The same value is handed to the UI thread side
        // (`ui.icons`) and the background resolvers (`role_resolver` / `thumbnail_resolver`). The
        // clones share the simplification caused by timeouts, so whichever hits a slow share
        // first, the other follows immediately.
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
            panels: vec![
                Box::new(crate::presentation::panels::AddressBarPanel::new()),
                Box::new(crate::presentation::panels::TreeViewPanel::new()),
            ],
            dir_watchers: Vec::new(),
            search_watchers: Vec::new(),
            // The tuning of automatic updates (#1375). When the settings change,
            // `on_settings_changed` takes it in again with `apply_config`, and re-attaches the
            // watching if it changed.
            watch: super::watch_state::WatchState::new(config),
            nav_sync: None,
            // The always-hidden patterns (#1457). When the settings change, `on_settings_changed`
            // takes them in again with `apply_config`, and if they changed, all panes are
            // re-listed and the tree is fetched again.
            global_hide: super::global_hide_state::GlobalHideState::new(config),
            // The already-applied values of natural order and always auto-fit (#2384). The models
            // of the file list and the tree are built with the flags at construction time, so the
            // flags at the moment the window is created are the origin. OK in the settings applies
            // by the difference from this value.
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
            info_links_notifier: notifiers.info_links,
            link_info_reader: Arc::new(crate::infrastructure::link_info::NativeLinkInfoReader),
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

/// The existence check passed to `startup_tabs` (#1376). A network path returns "exists" without
/// being checked.
///
/// The existence check is for `guarded_start_path` to fall back from a missing fixed folder to
/// `C:\`, and touching an unreachable server stalls the main thread for about 21 seconds before
/// the window is created. An absence on the network is left to the failure handling of the
/// asynchronous listing after the HWND is settled (notification, ancestor fallback).
fn startup_path_probe(
    path: &std::path::Path,
    is_network: bool,
    exists: impl FnOnce(&std::path::Path) -> bool,
) -> bool {
    is_network || exists(path)
}

/// Marks every restored tab except the active one as a background tab whose first listing is
/// deferred (`Tab::deferred_settle`, #3054).
///
/// Only the active tab is listed at startup (`DirectoryListingController::apply_initial_listing`);
/// the others are first listed when they are switched to. Without the mark that listing is an
/// ordinary re-listing (`NavKind::Replace`), which never consults the remembered cursor position
/// (#1405), so the tab landed on `..` and the exit then saved `..` over the remembered row. With the
/// mark it is a `NavKind::Settle`, the same as a middle-click background tab (#1418 / #2054) or a
/// tab set (#1396), and the completion looks the memory up.
///
/// A `Settle` brings the rest of that first listing along, and that is intended: the request is
/// built by `prepare_settle` (the path is normalized, as for any other place entered), and the
/// completion registers the place in the address history and the jump list
/// (`register_visited_location`). A restored tab is then treated exactly like a tab opened in the
/// background or by a tab set, which already do this when first shown. The SharePoint registration
/// on the same path cannot fire here — only local physical tabs and tag lists are restored
/// (`layout_controller::is_kept`). That holds only for the restored session, so this is called
/// from the restore path alone and not for the tabs of `--new-window <paths>`. Of those, only an
/// argument that may name a file is marked (`StartupTab::file_opens_parent`, #3153, in
/// `make_pane`): its `Settle` is what lets the worker open the parent instead, and it is then
/// registered like a plain launch argument, whose tab is opened with a `Settle` as well
/// (`NavigationController::open_argument_in_new_tab`).
///
/// **The active tab must stay unmarked**: it is listed synchronously at startup, which does not
/// clear the mark, so a marked active tab would turn its next refresh (`F5`) into a `Settle`.
fn defer_background_first_listings(pane: &mut Pane) {
    let active = pane.active_tab_index();
    for (index, tab) in pane.tabs.iter_mut().enumerate() {
        if index != active {
            tab.deferred_settle = true;
        }
    }
}

#[cfg(test)]
mod background_tab_tests {
    use super::defer_background_first_listings;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use std::path::PathBuf;

    /// Every restored tab but the active one gets the deferred-first-listing mark (#3054), including
    /// `tabs[0]` when another tab is the active one.
    #[test]
    fn restored_background_tabs_defer_their_first_listing() {
        let mut state = create_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\ca")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\cc")));
        pane.restore_active_tab_index(1);

        defer_background_first_listings(pane);

        let marks: Vec<bool> = pane.tabs.iter().map(|t| t.deferred_settle).collect();
        assert_eq!(
            marks,
            vec![true, false, true],
            "only the background tabs should defer their first listing"
        );
    }
}

#[cfg(test)]
mod startup_probe_tests {
    use super::startup_path_probe;
    use std::path::Path;

    /// A network path returns true without touching `exists`, and a local path returns the result
    /// as it is.
    #[test]
    fn startup_probe_keeps_network_path() {
        assert!(startup_path_probe(Path::new(r"\\srv\share"), true, |_| {
            panic!("the existence check was called for a network path")
        }));
        assert!(startup_path_probe(Path::new(r"C:\x"), false, |_| true));
        assert!(!startup_path_probe(Path::new(r"C:\x"), false, |_| false));
    }
}
