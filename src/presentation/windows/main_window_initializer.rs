use crate::application::job_manager::JobManager;
use crate::application::tree_item_model::TreeItemModel;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{
    DriveBarOperation, ListViewOperation, TreeViewOperation,
};
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::itemviews::item_list_view::ItemListView;
use crate::presentation::windows::window_state::DirectoryListingController;
use crate::presentation::windows::window_state::OmnibarController;
use crate::presentation::windows::window_state::TreeController;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
    /// Builds the tree's root nodes (the shell namespace roots, the This PC drives, and each
    /// cloud root) into the unified owner-draw view (tree mode). #480 Phase G-3.
    ///
    /// Instead of the native TreeView's sequential `insert_item`, the roots are set at once as a
    /// `TreeItemModel` with `set_model`, and a VirtualPath, a real icon, and (for clouds) a
    /// custom SVG icon are assigned to the returned node handles. Cloud roots are excluded from
    /// role resolution (#477).
    fn build_tree_roots(state: &mut WindowState, tv: &dyn TreeViewOperation) {
        Self::build_tree_roots_with_devices(
            state,
            tv,
            crate::infrastructure::wpd_filesystem::connected_devices(),
        );
    }

    /// The body of [`build_tree_roots`](Self::build_tree_roots) with the device enumeration passed
    /// in, so the Devices gate can be checked without a real device.
    fn build_tree_roots_with_devices(
        state: &mut WindowState,
        tv: &dyn TreeViewOperation,
        devices: Vec<crate::infrastructure::wpd_filesystem::WpdDeviceEntry>,
    ) {
        use crate::application::item_model::IconRef;
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::{SYNCED_ROOT_PATH, synced_folders};
        use crate::infrastructure::system_icon::resolve_icon;
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
        use crate::infrastructure::wsl_root_filesystem::{WSL_ROOT_PATH, wsl_distributions};

        // Icon-fetch tuning (#1374). This is tree construction = the **UI thread**, so the shell
        // API is not hit for the Pinned items and drives of a user who chose "simple for network
        // paths only". The copy is taken before the mutable borrow of `state` (the learned
        // results are shared).
        let icon_tuning = state.ui.icons.clone();
        // A shorthand that resolves the real path of one directory (every call in this scope goes
        // through it).
        let dir_icon = |path: &std::path::Path| {
            resolve_icon(path, FileType::Directory, "", false, &icon_tuning)
        };

        // In preparation for a rebuild (settings change, etc.), clean out the ledger of nodes tied
        // to the old model. `set_model` reassigns the arena indexes, so leaving old handles could
        // make them wrongly resolve to a different node. It is empty on the first build, so it is
        // a no-op.
        state.ui.tree_view_state.item_map.clear();
        state.ui.tree_view_state.resolved_role_handles.clear();
        state.ui.tree_view_state.in_flight_expansions.clear();
        state.ui.tree_view_state.in_flight_role_jobs.clear();
        // All ledgers that depend on node handles are discarded here. If only the record of
        // re-fetching (#1306) were kept, then when the cloud configuration is rebuilt with the
        // current URL unchanged, `reload_target` would match and not be cleared, and a **reused
        // numeric handle** would be treated as another node's "already re-fetched", suppressing a
        // needed Reload (a review finding).
        state.ui.tree_view_state.reload_target = None;
        state.ui.tree_view_state.reloaded_ancestors.clear();
        state.ui.tree_view_state.pending_parent_reloads.clear();

        // The spec for one node: display name, path, VirtualPath, initial iIcon, and whether the
        // icon is already settled and it is excluded from role resolution (SVG custom / pseudo
        // path, #477).
        struct RootSpec {
            item: FileItem,
            vpath: VirtualPath,
            icon: IconRef,
            resolved: bool,
        }

        let mut specs: Vec<RootSpec> = Vec::new();

        // The config is looked at by several sections (whether tags exist #1318 / the enabled
        // cloud services #639 / the collapsing of section headers #659), so it is read only once
        // before specs is built.
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();

        // The sections the user hid from the tree (#2999). A hidden section gets neither its
        // heading nor its children, and **its enumeration is skipped too** (WSL distributions,
        // synced folders, tags, pins, drives, cloud services) — hiding WSL exists precisely so
        // that its registry walk and its nodes stop. The only exception is Devices: the PnP
        // enumeration is kept as the origin of the plug/unplug diff (see the Devices block).
        //
        // Nothing else has to know: every later writer of a section (`refresh_drives_section`,
        // `add_pin_to_tree`, ...) looks the heading up and returns when it is absent, and
        // `sync_tree_to_current` skips an ancestor that has no node, so opening a path inside a
        // hidden section neither fails nor re-creates the node. The one writer that may create a
        // heading, `refresh_devices_section` (#3323), checks `hidden_sections` explicitly.
        let visible = |root_path: &str| !config.window.is_tree_section_hidden(root_path);
        state.ui.tree_view_state.hidden_sections = TreeController::hidden_section_roots(&config);
        // Recorded for the same reason (#3031): the Tags section below also depends on
        // `[tags] enabled`, and a settings change has to know what this model was built with.
        state.ui.tree_view_state.tags_disabled = !config.tags_enabled();

        // Adds an SVG as a custom icon (with an in-view cache; it does not grow on rebuild). Shared
        // by the Pinned section heading (114) and the cloud section heading / services
        // (113/107-112). The shell overlay (#898) is not attached to a custom (SVG) icon.
        let load_cloud_icon =
            |res_id: u16| -> IconRef { IconRef::plain(tv.custom_icon_from_svg(res_id, None)) };
        // Resolves the icon index of a section header from the single source of
        // section_header_icon (sharing the same table as the tab icons, #664). drives:// reuses
        // the PC shell icon.
        let header_icon = |path: &str| -> IconRef {
            use crate::presentation::icon_helper::SectionHeaderIcon;
            match crate::presentation::icon_helper::section_header_icon(path) {
                Some(SectionHeaderIcon::Svg { res_id, .. }) => {
                    IconRef::plain(tv.custom_icon_from_svg(res_id, None))
                }
                Some(SectionHeaderIcon::ShellFolder(parsing_name)) => {
                    dir_icon(std::path::Path::new(parsing_name))
                }
                // A header with no dedicated SVG (Devices). It is held as an index into the system
                // image list, so the custom list does not grow even when the tree is rebuilt.
                Some(SectionHeaderIcon::Stock(siid)) => {
                    match crate::presentation::icon_helper::stock_icon_system_index(siid) {
                        Some(index) => IconRef::plain(index),
                        None => IconRef::plain(
                            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                &FileType::Directory,
                                "",
                            ),
                        ),
                    }
                }
                None => IconRef::plain(
                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                        &FileType::Directory,
                        "",
                    ),
                ),
            }
        };

        // 1) Home — the card-style home screen (`home://` pseudo file system, #681).
        //    In #656 the UsersFiles shell folder (`::{59031a47-...}`) was reused to list the user
        //    folders, but in #681 Home became a card page of drives / Pinned / recents, so the
        //    node's destination is moved to the pseudo root. The user folders
        //    (Desktop / Downloads / Documents) can still be reached from the tree as the default
        //    pins of `pinned://`. The icon reuses the UsersFiles one as before
        //    (via `header_icon` = the single source of `section_header_icon`).
        //    It has no children (`build_home_children` is always empty), so no expand toggle
        //    appears.
        if visible(HOME_ROOT_PATH) {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-home"),
                    std::path::PathBuf::from(HOME_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(HOME_ROOT_PATH)),
                icon: header_icon(HOME_ROOT_PATH),
                resolved: true,
            });
        }

        // 1.5) Pinned — a section header (pinned:// pseudo file system, #657). Placed right under
        //    Home. The header is always shown even with 0 pins (treated as a main section, like
        //    Favorites in Files.app). Underneath are the real entities of each pin
        //    (local / cloud). A pin of a service root gets the brand SVG, a local one is left to
        //    role resolution (resolved=false) as an ordinary folder, and a cloud subfolder gets a
        //    fixed folder icon because its real path cannot be resolved. The shell resolution of
        //    the display name / icon accesses the real path, so it is wrapped in
        //    FAILCRITICALERRORS so that the UI thread does not block on a pin of a disconnected
        //    drive or unready media (the same guard as the drives:// enumeration, #657 review).
        let pinned_visible = visible(PINNED_ROOT_PATH);
        let pinned_children: Vec<RootSpec> = if !pinned_visible {
            Vec::new()
        } else {
            crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                state
                    .services
                    .cloud_fs
                    .pinned_folder_manager()
                    .map(|mgr| mgr.get())
                    .unwrap_or_default()
                    .iter()
                    .map(|path| {
                        let vpath = VirtualPath::from_string(path);
                        let name =
                            crate::infrastructure::pinned_root_filesystem::pinned_display_name(
                                path,
                            );
                        let (icon, resolved) = match crate::application::navigator::service_svg_id(
                            path,
                        ) {
                            Some(res_id) => (load_cloud_icon(res_id), true),
                            // When a WSL distribution share is pinned, the real UNC is not
                            // passed to the shell API and a fixed folder icon is used
                            // (`SHGetFileInfoW` would trigger a 9P mount and start the
                            // distribution. It is also excluded from role resolution, #658).
                            None if crate::domain::virtual_path::is_wsl_distro_root(
                                &vpath.to_path_buf(),
                            ) =>
                            {
                                (
                                    IconRef::plain(
                                        crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                            &FileType::Directory,
                                            "",
                                        ),
                                    ),
                                    true,
                                )
                            }
                            None if matches!(vpath, VirtualPath::Physical(_)) => {
                                (dir_icon(&vpath.to_path_buf()), false)
                            }
                            None => (
                                IconRef::plain(
                                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                        &FileType::Directory,
                                        "",
                                    ),
                                ),
                                true,
                            ),
                        };
                        RootSpec {
                            item: FileItem::new(
                                name,
                                vpath.to_path_buf(),
                                FileType::Directory,
                                0,
                                None,
                                0,
                            ),
                            vpath,
                            icon,
                            resolved,
                        }
                    })
                    .collect()
            })
        };
        let pinned_idx = if pinned_visible {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-pinned"),
                    std::path::PathBuf::from(PINNED_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(PINNED_ROOT_PATH)),
                icon: header_icon(PINNED_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        } else {
            None
        };

        // 1.6) Tags — a section header (tag:// pseudo file system, #1318). Placed right after
        //    Pinned (the same order as the display order of the scheme registry: "organizing axes
        //    that do not depend on location" on top, real containers below). The children are
        //    the defined tags, and the destination is `tag://{id}`.
        //
        //    **The children are drawn from `build_tag_children`.** This is to use the same source
        //    as the synthetic listing when `tag://` is opened in the ListView, so that the order
        //    and counts do not disagree between the tree and the file list (the same convention
        //    as `pinned://`, #657 / #664).
        //
        //    The header is shown even with 0 tags (the same as Pinned). `[tags] enabled = false`
        //    is the user's own explicit opt-out, so only then is the whole section left out —
        //    with badges, columns, and menus all stopped, it makes no sense for only the tree to
        //    keep the tags.
        //
        //    The node is a pseudo path, so it is not sent to role resolution (resolved=true), and
        //    the same tag-icon SVG as the header is **baked in that tag's color** and applied
        //    (#1771). Which picture is baked in which color is decided by
        //    `TreeController::tag_node_icon`, and it sees the same answer as the rows of the
        //    `tag://` file list.
        //
        //    **At startup the color may not be applied here.** The color table (`TagState`) is
        //    built by `LayoutController::apply_theme_all`, which runs after this function inside
        //    `WM_CREATE` — in that case it is baked with the plain tag icon, and the
        //    `apply_theme_all` right after re-bakes it (that one goes through
        //    `refresh_tag_section`). When this comes from `rebuild_tree_roots` on a settings
        //    change or a drive being plugged or unplugged, the color table already exists, so the
        //    color is applied on the spot.
        //    Hiding the section (#2999) leaves it out the same way, while badges, columns and
        //    menus keep working.
        let tags_shown = config.tags_enabled() && visible(TAG_ROOT_PATH);
        // The color table is an `Arc` handle, so even when cloned there is only one real
        // entity. It is taken out before the children are built so that it does not overlap the
        // mutable borrow of `state`.
        let tag_state = state.ui.tags.clone();
        let tag_children: Vec<RootSpec> = if tags_shown {
            crate::infrastructure::tag_aggregate_filesystem::build_tag_children(
                &state.services.cloud_fs.tag_manager(),
            )
            .into_iter()
            .map(|item| {
                let path_str = item.path.to_string_lossy().to_string();
                let vpath = VirtualPath::from_string(&path_str);
                RootSpec {
                    item,
                    vpath,
                    icon: crate::presentation::windows::window_state::TreeController::tag_node_icon(
                        tv, &tag_state, &path_str,
                    ),
                    resolved: true,
                }
            })
            .collect()
        } else {
            Vec::new()
        };
        let tag_idx = if tags_shown {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-tags"),
                    std::path::PathBuf::from(TAG_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(TAG_ROOT_PATH)),
                icon: header_icon(TAG_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        } else {
            None
        };

        // 2) Drives — a section header (drives:// pseudo file system). It replaces the old "PC"
        //    node, and the icon reuses the system icon of the PC shell folder.
        let drives_idx = if visible(DRIVES_ROOT_PATH) {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-drives"),
                    std::path::PathBuf::from(DRIVES_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(DRIVES_ROOT_PATH)),
                icon: header_icon(DRIVES_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        } else {
            None
        };

        // The children of the cloud section. Only services enabled in settings are shown (#639).
        // The authentication state does not matter: an enabled service is shown even when not
        // signed in.
        // Restore the collapsed state of the section headers (#659). The config keeps only "the
        // collapsed side", so **a section not in the list defaults to expanded**. Even if the
        // configuration changes by disabling the cloud or adding a section, a missing key falls
        // back to expanded automatically.
        let collapsed_sections: std::collections::HashSet<&str> = config
            .window
            .collapsed_tree_sections
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(String::as_str)
            .collect();
        // A section header is expanded only when there is no collapse specification. The initial
        // state of a node is unexpanded, so not expanding it is itself the restore of "collapsed"
        // (the children are already attached and merely hidden). `root_path` must match the key
        // returned by the saving side (`collect_collapsed_sections`), so always pass the
        // `*_ROOT_PATH` constant that both sides match against (writing a literal directly would
        // not notice if only one side drifted).
        let expand_section = |root_path: &str, node: usize| {
            if !collapsed_sections.contains(root_path) {
                tv.expand_node(node);
            }
        };

        // The cloud service definitions (label / root path / SVG / enabled check) are drawn from
        // the single source shared with the synthetic listing of cloud:// (cloud_services).
        // A hidden cloud section (#2999) takes the same "no children = no section" path.
        let cloud_visible = visible(CLOUD_ROOT_PATH);
        let cloud_children: Vec<RootSpec> = crate::application::navigator::cloud_services()
            .iter()
            .filter(|svc| cloud_visible && (svc.enabled)(&config))
            .map(|svc| RootSpec {
                item: FileItem::new(
                    (svc.label)(),
                    std::path::PathBuf::from(svc.root_path),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: (svc.root_vpath)(),
                icon: load_cloud_icon(svc.svg_res_id),
                resolved: true,
            })
            .collect();

        // 3) Cloud Drives — a section header (cloud:// pseudo file system).
        //    If all services are disabled, the section itself is not shown (consistent with #639).
        let cloud_idx = if cloud_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-cloud"),
                    std::path::PathBuf::from(CLOUD_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(CLOUD_ROOT_PATH)),
                icon: header_icon(CLOUD_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 3.5) Synced folders — a section header (sync:// pseudo file system, #1508). The children
        //    are the detected real paths (sync roots of OneDrive, Dropbox, etc.). With 0 items the
        //    section itself is not shown. The children's icons follow the same rule as the
        //    real-path children of Pinned (the initial value is resolve_icon, and with
        //    resolved=false role resolution overwrites it with the shell icon).
        //    A hidden section (#2999) skips the detection itself (it reads other apps' settings).
        let synced_children: Vec<RootSpec> = if visible(SYNCED_ROOT_PATH) {
            synced_folders()
                .into_iter()
                .map(|f| RootSpec {
                    item: FileItem::new(f.name, f.path.clone(), FileType::Directory, 0, None, 0),
                    icon: dir_icon(&f.path),
                    vpath: VirtualPath::Physical(f.path),
                    resolved: false,
                })
                .collect()
        } else {
            Vec::new()
        };
        let synced_idx = if synced_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-synced"),
                    std::path::PathBuf::from(SYNCED_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(SYNCED_ROOT_PATH)),
                icon: header_icon(SYNCED_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 4) WSL — a section header (wsl:// pseudo file system, #658). The children are the
        //    registered distributions. If WSL is not installed (= 0 items), the section itself is
        //    not shown (the same treatment as all clouds disabled). The enumeration only reads the
        //    registry, so it does not affect startup time even on a machine without it. The child
        //    nodes get resolved=true plus a generic folder icon. If the shell API were thrown at
        //    the real UNC path, role resolution would trigger a 9P mount and every distribution,
        //    including docker-desktop, would be started at launch.
        //    A hidden section (#2999) skips the registry walk too.
        let wsl_children: Vec<RootSpec> = if visible(WSL_ROOT_PATH) {
            wsl_distributions()
                .into_iter()
                .map(|d| RootSpec {
                    item: FileItem::new(
                        d.name,
                        d.unc_path.clone(),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    ),
                    vpath: VirtualPath::Physical(d.unc_path),
                    icon: IconRef::plain(
                        crate::infrastructure::system_icon::get_file_icon_index_virtual(
                            &FileType::Directory,
                            "",
                        ),
                    ),
                    resolved: true,
                })
                .collect()
        } else {
            Vec::new()
        };
        let wsl_idx = if wsl_children.is_empty() {
            None
        } else {
            let idx = specs.len();
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-section-wsl"),
                    std::path::PathBuf::from(WSL_ROOT_PATH),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(WSL_ROOT_PATH)),
                icon: header_icon(WSL_ROOT_PATH),
                resolved: true,
            });
            Some(idx)
        };

        // 4.5) Devices — a section header (devices:// pseudo file system, #1401). The children are
        //    the WPD (MTP/PTP) devices connected at startup, and the destination is
        //    `wpd://<name>/`. Like WSL, **no devices = no section**: plugging the first device in
        //    inserts the heading and unplugging the last one removes it
        //    (`refresh_devices_section`, #2758 / #3323). The enumeration only reads the OS PnP
        //    list and does not communicate with the devices.
        //    The children get resolved=true plus a stock icon (`wpd://` has no real path even if
        //    sent to role resolution).
        //
        //    **A hidden section (#2999) still enumerates.** The enumeration is also the origin of
        //    the plug/unplug diff that the tabs follow (#2758), and a tab can still have a device
        //    open from the address bar or the history. Starting the diff from an empty list would
        //    make the first notification treat every connected device as newly arrived (a spurious
        //    re-read of those tabs) and lose the name shift of a device that was already there.
        let devices_visible = visible(DEVICES_ROOT_PATH);
        let device_children: Vec<RootSpec> = devices
            .iter()
            .filter(|_| devices_visible)
            .map(|d| RootSpec {
                item: TreeController::device_root_item(&d.name),
                vpath: TreeController::device_root_vpath(&d.name),
                icon: TreeController::device_icon(),
                resolved: true,
            })
            .collect();
        // Make it the origin of the plug/unplug diff (#2758). It is set again every time the tree
        // is rebuilt, so the reference for matching does not disagree with the tree's children.
        crate::presentation::windows::window_state::WpdDeviceController::remember(state, devices);
        // The collapsed state to restore when the section has no node and comes back later.
        state.ui.tree_view_state.devices_collapsed = collapsed_sections.contains(DEVICES_ROOT_PATH);
        let devices_idx = if devices_visible && !device_children.is_empty() {
            let idx = specs.len();
            specs.push(RootSpec {
                item: TreeController::devices_section_item(),
                vpath: VirtualPath::Physical(std::path::PathBuf::from(DEVICES_ROOT_PATH)),
                icon: TreeController::devices_header_icon(),
                resolved: true,
            });
            Some(idx)
        } else {
            None
        };

        // 5) Network / 6) Recycle Bin — placed at the end as standalone shell nodes.
        let shell_tail_roots: [(&str, String); 2] = [
            (
                crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME,
                crate::fl!("shell-network"),
            ),
            (
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME,
                crate::fl!("shell-recycle-bin"),
            ),
        ];
        for (parsing_name, fallback) in &shell_tail_roots {
            let path = std::path::PathBuf::from(parsing_name);
            let display_name = state
                .services
                .shell_fs
                .get_display_name(&path)
                .unwrap_or_else(|| fallback.clone());
            let icon = dir_icon(&path);
            specs.push(RootSpec {
                item: FileItem::new(display_name, path, FileType::Directory, 0, None, 0),
                vpath: VirtualPath::Shell(parsing_name.to_string()),
                icon,
                resolved: false,
            });
        }

        // Put the roots into the model at once, and get the node handles in input order.
        let roots: Vec<FileItem> = specs.iter().map(|s| s.item.clone()).collect();
        tv.set_model(Box::new(TreeItemModel::new(roots)));
        let root_handles = tv.root_nodes();

        // Common handling for registering in the node ledger (the same for roots and section
        // children).
        let register = |state: &mut WindowState, node, spec: &RootSpec| {
            if spec.icon.index >= 0 {
                tv.apply_resolved_icon_for_node(node, spec.icon);
            }
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, spec.vpath.clone());
            // Nodes with an SVG custom icon already set, and pseudo-path nodes, are excluded from
            // role resolution (#477).
            if spec.resolved {
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
        };

        for (node, spec) in root_handles.iter().zip(specs.iter()) {
            register(state, *node, spec);
        }

        // Add the drives, already expanded, directly under the Drives section.
        if let Some(idx) = drives_idx
            && let Some(&drives_node) = root_handles.get(idx)
            && let Ok(drives) = state.services.file_system.list_drives()
        {
            let drive_items: Vec<FileItem> = drives
                .iter()
                .map(|d| {
                    FileItem::new(
                        d.clone(),
                        std::path::PathBuf::from(d),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )
                })
                .collect();
            let drive_icons: Vec<IconRef> = drives
                .iter()
                .map(|d| dir_icon(std::path::Path::new(d)))
                .collect();
            let drive_vpaths: Vec<VirtualPath> = drives
                .iter()
                .map(|d| VirtualPath::Physical(std::path::PathBuf::from(d)))
                .collect();
            let handles = tv.set_children(drives_node, drive_items);
            for ((node, vpath), icon) in handles.iter().zip(drive_vpaths).zip(drive_icons) {
                if icon.index >= 0 {
                    tv.apply_resolved_icon_for_node(*node, icon);
                }
                state.ui.tree_view_state.item_map.insert(*node, vpath);
            }
            expand_section(DRIVES_ROOT_PATH, drives_node);
        }

        // Add the pins, already expanded, in config order directly under the Pinned section
        // (#657). They are not sorted by name; the insertion order is kept
        // (set_children_ordered). Each pin node can be expanded and navigated like an ordinary
        // folder, and for the targets of role resolution (those with resolved=false) the icon is
        // resolved asynchronously.
        if let Some(idx) = pinned_idx
            && let Some(&pinned_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = pinned_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(pinned_node, items);
            for (node, spec) in handles.iter().zip(pinned_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(PINNED_ROOT_PATH, pinned_node);
        }

        // Add the defined tags, already expanded, directly under the Tags section (#1318). The
        // order is the definition order (creation order) = the order `build_tag_children`
        // returns, so they are not sorted by name.
        if let Some(idx) = tag_idx
            && let Some(&tag_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = tag_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(tag_node, items);
            for (node, spec) in handles.iter().zip(tag_children.iter()) {
                register(state, *node, spec);
                // **Make tag nodes leaves.** The kind is directory, so left alone an expand toggle
                // appears, but what lies beyond is the aggregate of `tag://{id}` = a view, not a
                // real entity, and the tree expansion (`load_tree_children`) would flow to the
                // local FS and always come back empty. If empty children are attached to make it
                // "loaded, 0 children", the triangle itself disappears. In the Finder / Files
                // sidebar too, a tag is a leaf that is only selected, not something to descend
                // into.
                tv.set_children(*node, Vec::new());
            }
            expand_section(TAG_ROOT_PATH, tag_node);
        }

        // Add the enabled services, already expanded, directly under the Cloud section.
        if let Some(idx) = cloud_idx
            && let Some(&cloud_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = cloud_children.iter().map(|s| s.item.clone()).collect();
            // To keep the services' fixed arrangement (SharePoint→OneDrive→GD→Dropbox→Box), they
            // are attached in a fixed order without sorting by name (#656).
            let handles = tv.set_children_ordered(cloud_node, items);
            for (node, spec) in handles.iter().zip(cloud_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(CLOUD_ROOT_PATH, cloud_node);
        }

        // Add the detected sync roots, already expanded, directly under the Synced folders section
        // (#1508). The order (by display name) is decided on the synced_folders() side, so they
        // are not sorted by name.
        if let Some(idx) = synced_idx
            && let Some(&synced_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = synced_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(synced_node, items);
            for (node, spec) in handles.iter().zip(synced_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(SYNCED_ROOT_PATH, synced_node);
        }

        // Add the distributions, already expanded, directly under the WSL section (#658). The
        // order (ascending by name) is decided on the wsl_distributions() side, so they are not
        // sorted by name.
        if let Some(idx) = wsl_idx
            && let Some(&wsl_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = wsl_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(wsl_node, items);
            for (node, spec) in handles.iter().zip(wsl_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(WSL_ROOT_PATH, wsl_node);
        }

        // Add the connected WPD devices, already expanded, directly under the Devices section
        // (#1401). The order (by PnP ID) is decided on the connected_devices() side, so they are
        // not sorted by name.
        if let Some(idx) = devices_idx
            && let Some(&devices_node) = root_handles.get(idx)
        {
            let items: Vec<FileItem> = device_children.iter().map(|s| s.item.clone()).collect();
            let handles = tv.set_children_ordered(devices_node, items);
            for (node, spec) in handles.iter().zip(device_children.iter()) {
                register(state, *node, spec);
            }
            expand_section(DEVICES_ROOT_PATH, devices_node);
        }
    }

    /// Rebuilds the tree's root nodes (call it when a settings change flips a cloud on/off).
    /// `build_tree_roots` takes `&mut state` and `&dyn TreeViewOperation` at the same time, so
    /// the view is taken out once to avoid a borrow conflict.
    pub fn rebuild_tree_roots(state: &mut WindowState) {
        if let Some(view) = state.ui.tree_view_state.view.take() {
            Self::build_tree_roots(state, view.as_ref());
            state.ui.tree_view_state.view = Some(view);
            // Rebuilding the model loses the narrowing, so if the tree was being narrowed, apply
            // it again (#1447).
            OmnibarController::reapply_tree_filter(state);
            // The rebuild removes the node that the selection was locked on, so the tree selection
            // lock is released too (#1898). Realigning is done by the caller's `PanelHost::reload`
            // (it passes straight through while locked).
            TreeController::release_lock_without_realign(state);
        }
    }

    /// Test variant of [`rebuild_tree_roots`](Self::rebuild_tree_roots) with an injected device
    /// enumeration. It runs the same post-steps.
    #[cfg(test)]
    fn rebuild_tree_roots_with_devices(
        state: &mut WindowState,
        devices: Vec<crate::infrastructure::wpd_filesystem::WpdDeviceEntry>,
    ) {
        if let Some(view) = state.ui.tree_view_state.view.take() {
            Self::build_tree_roots_with_devices(state, view.as_ref(), devices);
            state.ui.tree_view_state.view = Some(view);
            OmnibarController::reapply_tree_filter(state);
            TreeController::release_lock_without_realign(state);
        }
    }

    /// Queues the config's `window.expanded_tree_nodes` (#1456) into
    /// [`TreeViewState::pending_expansions`](crate::presentation::windows::window_state::TreeViewState::pending_expansions).
    /// Call it only once, at startup.
    ///
    /// The gate goes through the **same function** as the saving side
    /// ([`TreeController::is_persistable_expansion_path`]). The config can be written by hand,
    /// so a gate placed only on the saving side cannot block it — queuing a cloud or network
    /// path makes merely opening the app run an OAuth refresh, an SFTP connection, or a WSL
    /// start. If the rule is copied to 2 places, it goes unnoticed when only one of them is
    /// loosened, so the determination is consolidated into one.
    ///
    /// The order is kept as in the config (the saving side writes shallow ones first).
    /// `apply_pending_expansions` processes from the head, so ancestors open first.
    pub fn seed_pending_tree_expansions(state: &mut WindowState) {
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        state.ui.tree_view_state.pending_expansions = config
            .window
            .expanded_tree_nodes
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(std::path::PathBuf::from)
            .filter(|p| TreeController::is_persistable_expansion_path(p))
            .map(VirtualPath::Physical)
            .collect();
    }

    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to initialize the window and its controls.
    pub unsafe fn initialize(
        window: HWND,
        state: &mut WindowState,
    ) -> Result<(), windows::core::Error> {
        use crate::presentation::constants::id;

        let _ = menu::create_menu(window);

        let address_bar =
            crate::presentation::components::address_bar::AddressBar::new(window, id::ADDRESS_BAR);
        let breadcrumb_bar = crate::presentation::components::breadcrumb_bar::BreadcrumbBar::new(
            window,
            id::BREADCRUMB_BAR,
        );
        let toolbar = Toolbar::new(window, id::DRIVE_BAR);
        // The permanent bookmark bar (#1431). A direct child of the main window (because the drop
        // receiver looks up `WindowState` from `GetParent`).
        let folder_bar =
            crate::presentation::components::folder_bar::FolderBar::new(window, id::FOLDER_BAR);
        let status_bar = StatusBar::new(window, id::STATUS_BAR);
        let tree_view = ItemListView::new_tree(window, id::TREE_VIEW, &state.ui.theme_state.theme);
        // The UI delegate for showing the overwrite conflict dialog from a worker thread.
        let ui_delegate = std::sync::Arc::new(
            crate::presentation::windows::job_ui_delegate::Win32JobUiDelegate::new(
                state.services.dialog_service.clone(),
                window,
            ),
        );
        let job_manager = JobManager::new_with_ui_delegate(
            state.services.file_operation_notifier.clone(),
            ui_delegate,
            state.services.list_directory_notifier.clone(),
            state.services.tree_expansion_notifier.clone(),
            state.services.role_resolved_notifier.clone(),
            state.services.sort_done_notifier.clone(),
            state.services.preview_ready_notifier.clone(),
            state.services.shortcut_resolved_notifier.clone(),
            state.services.duplicate_name_resolved_notifier.clone(),
            state.services.folder_size_notifier.clone(),
            state.services.archive_password.clone(),
        );
        // The initial application of parallel execution (#1475). Once, at startup. Later changes
        // are passed on by `on_settings_changed`.
        let startup_config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        job_manager.set_parallel_transfers(startup_config.parallel_transfers());
        // The Virtual Trash policy (#1434) is likewise once at startup. Afterwards,
        // `on_settings_changed`.
        job_manager.set_virtual_trash(
            crate::domain::virtual_trash::VirtualTrashPolicy::from_config(
                &startup_config,
                crate::infrastructure::app_paths::virtual_trash_dir(),
                state.services.file_system.clone(),
            ),
        );
        // The retention count of the persistent operation log (#1449) is likewise once at
        // startup. Afterwards, `on_settings_changed`.
        crate::infrastructure::operation_log_repository::OperationLogWriter::global()
            .set_max_entries(startup_config.operation_log_max_entries());

        if let Ok(ab) = address_bar {
            // Feeding the history and bookmarks is consolidated in OmnibarController (#42: it
            // shares the same procedure as the restore when command mode ends).
            state.ui.ui_components.address_bar = Some(Box::new(ab));
            crate::presentation::windows::window_state::OmnibarController::rebuild_history_items(
                state,
            );
        }
        if let Ok(bc) = breadcrumb_bar {
            state.ui.ui_components.breadcrumb_bar = Some(bc);
        }
        // Settle the visibility to match the default mode (breadcrumb). The COMBOBOX is created
        // with WS_VISIBLE, so without passing through here the edit field would stay visible
        // (#676).
        crate::presentation::windows::window_state::OmnibarController::apply_mode_visibility(state);

        // Initialize Panes (ListViews and TabControls)
        for (pane_idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            let lv_id = if pane_idx == 0 {
                id::LIST_VIEW
            } else {
                id::LIST_VIEW_2
            };
            let tc_id = if pane_idx == 0 {
                id::TAB_CONTROL_1
            } else {
                id::TAB_CONTROL_2
            };

            // Create ListView (the unified owner-draw view) for each tab
            let active_tab_idx = pane.active_tab_index();
            for (tab_idx, tab) in pane.tabs.iter_mut().enumerate() {
                if let Ok(lv) = crate::presentation::itemviews::item_list_view::ItemListView::new(
                    window,
                    lv_id,
                    &state.ui.theme_state.theme,
                ) {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    // Set visibility: only active tab is visible
                    let is_active = tab_idx == active_tab_idx;
                    boxed_lv.set_visible(is_active);

                    tab.list_view = Some(boxed_lv);
                }
            }

            // The home view (#681) is one per pane. It is hidden when created, and only while
            // `home://` is open does `HomeController` swap it in for the file list view.
            if let Ok(hv) = crate::presentation::components::home_view::HomeView::new(
                window,
                if pane_idx == 0 {
                    id::HOME_VIEW_1
                } else {
                    id::HOME_VIEW_2
                },
                &state.ui.theme_state.theme,
            ) {
                pane.home_view = Some(hv);
            }

            // Initialize TabControl
            if let Ok(mut tc) =
                crate::presentation::components::tab_control::TabControl::new(window, tc_id)
            {
                use crate::presentation::components::specs::TabControlOperation;
                tc.set_dpi(state.ui.theme_state.theme.dpi);
                pane.tab_control = Some(Box::new(tc));
                pane.sync_tabs();
            }
        }
        if let Ok(tb) = toolbar {
            // Populate drives directly
            if let Some(db) = tb.get_drive_bar() {
                if let Ok(drives) = state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .list_drives()
                {
                    for d in drives {
                        db.add_drive(&d);
                    }
                }
                // Initial selection based on current path (C:\)
                db.set_cur_sel(0);
            }
            state.ui.ui_components.toolbar = Some(Box::new(tb));
        }
        match folder_bar {
            Ok(fb) => {
                state.ui.ui_components.folder_bar = Some(Box::new(fb));
                crate::presentation::windows::window_state::FolderBarController::sync(state);
            }
            Err(e) => log::warn!("Could not create the folder bar: {e}"),
        }
        if let Ok(sb) = status_bar {
            sb.set_parts(&[-1]);
            let sb_handle = sb.get_handle();
            state.ui.ui_components.status_bar = Some(sb);
            // Initialize the cloud icon component
            let dpi = state.ui.theme_state.theme.dpi;
            state.ui.ui_components.cloud_status_icons =
                crate::presentation::components::cloud_status_icons::CloudStatusIcons::create(
                    window, sb_handle, dpi,
                );
        }

        if let Ok(tv) = tree_view {
            Self::build_tree_roots(state, &tv);
            state.ui.tree_view_state.view = Some(Box::new(tv));
        }

        // Reopen the folder nodes that were expanded at the last exit (#1456). Here we **only
        // queue** them; the actual opening is done by `TreeController::apply_pending_expansions`
        // — it has to go from the ancestors down, waiting for each child load to complete and
        // advancing one level at a time. The first push is made by the `AppMessage::SyncTree`
        // posted below.
        //
        // **The queuing is in `initialize`, not in `build_tree_roots`.** The latter is also
        // called from `rebuild_tree_roots` on a settings change or a drive being plugged or
        // unplugged, so queuing again from the config there would revive "the expansion at the
        // last exit" over and over during a session.
        Self::seed_pending_tree_expansions(state);

        state.services.job_manager = Some(job_manager);

        // The initial display is built synchronously. A completion notification from the
        // Concurrent lane would be discarded with HWND=0 if posted before `notifier.set_hwnd`
        // (after `CreateWindowExW` returns in main_window.rs), so here inside WM_CREATE it is
        // fetched synchronously with `list_current` and drawn directly. Later navigation is
        // asynchronous.
        //
        // A pane whose enumeration failed is left marked in `Tab::initial_listing_failed`, and
        // after the HWND is settled `NavigationController::retry_failed_initial_listings` reopens
        // it through the normal route (#1956).
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            DirectoryListingController::apply_initial_listing(state, pane_index);
        }

        // Request a sync for the initial selection
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::SyncTree,
        );

        // The initial focus goes to the left pane's **content view**. The file list must not be
        // named directly — when launching on Home (`home://`, #681) (Home mode of #1472, or the
        // restore of a session that exited with Home open), the hidden file list would hold the
        // focus, and Home's arrow keys / Enter / Space would stop working. The decision of the
        // destination is held by `focus_content_view`.
        //
        // `FocusedPane` is a two-way choice between "the tree" and "the pane content", so it
        // stays `ListView` for Home too (the same as the handling of `HVN_GOT_FOCUS`).
        if let Some(focused) =
            crate::presentation::windows::window_state::LayoutController::focus_content_view(
                state, 0,
            )
        {
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(focused);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfigStore;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::temp_files::TempConfig;

    /// **Only local absolute paths** are queued (#1456).
    ///
    /// Queuing a UNC path (including `\\wsl.localhost\<name>`) triggers a 9P mount and starts the
    /// distribution just by launching (#658). For a disconnected share, the enumeration blocks
    /// for a long time.
    ///
    /// Even if the saving side narrows it down, the config can be written by hand. Unless the
    /// same gate is placed on the restoring side, merely opening the app runs a cloud
    /// enumeration (= an OAuth refresh) or an SFTP connection. The pseudo roots of section
    /// headers also fall at the same gate — their state is held separately by
    /// `collapsed_tree_sections`.
    #[test]
    fn seeding_accepts_only_local_absolute_paths() {
        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut config = repo.load();
        config.window.expanded_tree_nodes = Some(vec![
            r"C:\work".to_string(),
            "gdrive://root/x".to_string(),
            "drives://".to_string(),
            r"\\server\share".to_string(),
            r"\\wsl.localhost\Ubuntu\home".to_string(),
            r"relative\path".to_string(),
        ]);
        repo.save(&config).expect("failed to save config");

        let mut state = create_test_state();
        state.services.config_repository = Some(repo);

        MainWindowInitializer::seed_pending_tree_expansions(&mut state);

        assert_eq!(
            state.ui.tree_view_state.pending_expansions,
            vec![VirtualPath::Physical(std::path::PathBuf::from(r"C:\work"))],
            "cloud, section pseudo roots, relative paths, and UNC (including WSL) are not queued"
        );
    }

    /// Nothing is queued for an old config that has no such key at all (#1456).
    #[test]
    fn seeding_is_empty_without_the_config_key() {
        let config_file = TempConfig::new();
        let mut state = create_test_state();
        state.services.config_repository = Some(config_file.shared());

        MainWindowInitializer::seed_pending_tree_expansions(&mut state);

        assert!(state.ui.tree_view_state.pending_expansions.is_empty());
    }

    /// The root paths registered for the tree's root nodes.
    fn root_paths(state: &WindowState) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.root_nodes()
            .into_iter()
            .filter_map(|node| state.ui.tree_view_state.item_map.get(&node))
            .map(|vpath| vpath.to_path_buf().to_string_lossy().into_owned())
            .collect()
    }

    /// A hidden section gets no node at all, and the sections that are not hidden stay (#2999).
    ///
    /// **Fails when**: `build_tree_roots` ignores `window.hidden_tree_sections` for Tags, Devices or
    /// Cloud (a service is enabled, so the Cloud section would otherwise appear), or hides more
    /// than what is listed.
    ///
    /// Devices is tested with one injected device, so the hidden gate is what keeps it out.
    ///
    /// **Not detected here**: WSL and Synced folders. Their children come from the machine (the
    /// registry, other apps' settings) and there is no seam to stub them, so on a machine without
    /// them the section is absent whether or not it is hidden. The assertion still holds on a
    /// machine that has them.
    #[test]
    fn build_tree_roots_omits_hidden_sections() {
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
        use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

        let hidden = [
            WSL_ROOT_PATH,
            DEVICES_ROOT_PATH,
            SYNCED_ROOT_PATH,
            TAG_ROOT_PATH,
            CLOUD_ROOT_PATH,
        ];
        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut config = repo.load();
        config.window.hidden_tree_sections = Some(hidden.iter().map(|s| s.to_string()).collect());
        // Enable a service so that the Cloud section is present unless it is hidden.
        config.dropbox = Some(crate::domain::config::DropboxConfig {
            client_id: None,
            enabled: Some(true),
        });
        repo.save(&config).expect("failed to save config");

        let mut state = create_test_state();
        state.services.config_repository = Some(repo);
        state.ui.tree_view_state.view = Some(Box::new(
            crate::tests::mocks::ui_mock::MockTreeView::new(Vec::new()),
        ));

        MainWindowInitializer::rebuild_tree_roots_with_devices(&mut state, vec![test_device()]);

        let roots = root_paths(&state);
        let dropbox_root = crate::application::navigator::cloud_services()
            .iter()
            .find(|svc| (svc.enabled)(&config))
            .map(|svc| (svc.root_vpath)())
            .expect("the enabled Dropbox service");
        assert!(
            !state
                .ui
                .tree_view_state
                .item_map
                .values()
                .any(|v| *v == dropbox_root),
            "the service under a hidden Cloud section must not be built"
        );
        for root in hidden {
            assert!(
                !roots.iter().any(|r| r == root),
                "{root} is hidden and must have no node: {roots:?}"
            );
            assert!(
                !state
                    .ui
                    .tree_view_state
                    .item_map
                    .values()
                    .any(|v| v.to_path_buf().to_string_lossy() == root),
                "{root} must not be registered anywhere in item_map"
            );
        }
        for root in [HOME_ROOT_PATH, PINNED_ROOT_PATH, DRIVES_ROOT_PATH] {
            assert!(
                roots.iter().any(|r| r == root),
                "{root} is not hidden and must stay: {roots:?}"
            );
        }
        assert_eq!(
            state.ui.tree_view_state.hidden_sections,
            vec![
                TAG_ROOT_PATH,
                CLOUD_ROOT_PATH,
                SYNCED_ROOT_PATH,
                WSL_ROOT_PATH,
                DEVICES_ROOT_PATH
            ],
            "the applied set is recorded in section_specs() order"
        );
    }

    /// Turning tags off and on again and rebuilding drops and restores the Tags section, and the
    /// applied value follows each time (#3031).
    ///
    /// **Fails when**: `build_tree_roots` stops recording `tags_disabled` (or records it stale),
    /// so a settings change cannot see the switch, or stops leaving the section out for disabled
    /// tags.
    #[test]
    fn build_tree_roots_follows_tags_enabled() {
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;

        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut state = create_test_state();
        state.services.config_repository = Some(repo.clone());
        state.ui.tree_view_state.view = Some(Box::new(
            crate::tests::mocks::ui_mock::MockTreeView::new(Vec::new()),
        ));

        let set_tags = |enabled: bool| {
            let mut config = repo.load();
            config.tags = Some(crate::domain::config::TagConfig {
                enabled: Some(enabled),
            });
            repo.save(&config).expect("failed to save config");
        };

        set_tags(false);
        MainWindowInitializer::rebuild_tree_roots(&mut state);
        assert!(
            !root_paths(&state).iter().any(|r| r == TAG_ROOT_PATH),
            "disabled tags must leave the Tags section out"
        );
        assert!(state.ui.tree_view_state.tags_disabled);

        set_tags(true);
        MainWindowInitializer::rebuild_tree_roots(&mut state);
        assert!(
            root_paths(&state).iter().any(|r| r == TAG_ROOT_PATH),
            "enabled tags must bring the Tags section back"
        );
        assert!(!state.ui.tree_view_state.tags_disabled);
    }

    /// One injected device for the tests that cannot depend on the real machine.
    fn test_device() -> crate::infrastructure::wpd_filesystem::WpdDeviceEntry {
        crate::infrastructure::wpd_filesystem::WpdDeviceEntry {
            name: "Cam".to_string(),
            pnp_id: "usb#1".to_string(),
        }
    }

    /// The Devices section is built only while a device is connected (#3323), and the collapsed
    /// entry of the config is kept for the moment it comes back.
    ///
    /// **Fails when**: the heading is pushed with 0 devices (or left out with a device), the
    /// device child is not registered, or `devices_collapsed` is not seeded from
    /// `collapsed_tree_sections`.
    #[test]
    fn build_tree_roots_shows_devices_only_with_a_device() {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;

        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut config = repo.load();
        config.window.collapsed_tree_sections = Some(vec![DEVICES_ROOT_PATH.to_string()]);
        repo.save(&config).expect("failed to save config");

        for with_device in [false, true] {
            let mut state = create_test_state();
            state.services.config_repository = Some(repo.clone());
            state.ui.tree_view_state.view = Some(Box::new(
                crate::tests::mocks::ui_mock::MockTreeView::new(Vec::new()),
            ));
            let devices = if with_device {
                vec![test_device()]
            } else {
                Vec::new()
            };

            MainWindowInitializer::rebuild_tree_roots_with_devices(&mut state, devices);

            assert_eq!(
                root_paths(&state).iter().any(|r| r == DEVICES_ROOT_PATH),
                with_device
            );
            assert_eq!(
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .values()
                    .any(|v| *v == TreeController::device_root_vpath("Cam")),
                with_device
            );
            assert!(state.ui.tree_view_state.devices_collapsed);
        }
    }

    /// Hiding the always-present sections (Home, Pinned, Drives) removes them too, and the shell
    /// nodes (Network, Recycle Bin) remain (#2999).
    ///
    /// **Fails when**: one of the sections that used to be pushed unconditionally is still pushed.
    #[test]
    fn build_tree_roots_can_hide_the_always_present_sections() {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let config_file = TempConfig::new();
        let repo = config_file.shared();
        let mut config = repo.load();
        config.window.hidden_tree_sections = Some(
            crate::application::navigator::section_specs()
                .iter()
                .map(|s| s.root_path.to_string())
                .collect(),
        );
        repo.save(&config).expect("failed to save config");

        let mut state = create_test_state();
        state.services.config_repository = Some(repo);
        state.ui.tree_view_state.view = Some(Box::new(
            crate::tests::mocks::ui_mock::MockTreeView::new(Vec::new()),
        ));

        MainWindowInitializer::rebuild_tree_roots_with_devices(&mut state, vec![test_device()]);

        let roots = root_paths(&state);
        for root in [
            HOME_ROOT_PATH,
            PINNED_ROOT_PATH,
            DRIVES_ROOT_PATH,
            DEVICES_ROOT_PATH,
        ] {
            assert!(!roots.iter().any(|r| r == root), "{root}: {roots:?}");
        }
        assert_eq!(
            roots.len(),
            2,
            "only Network and Recycle Bin remain: {roots:?}"
        );
    }
}
