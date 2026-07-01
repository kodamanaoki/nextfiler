use crate::application::job_manager::JobManager;
use crate::application::tree_item_model::TreeItemModel;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TreeViewOperation,
};
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::itemviews::item_list_view::ItemListView;
use crate::presentation::windows::window_state::{WindowState, pane_controller::PaneController};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW, RegisterClassW, WNDCLASSW};
use windows::core::w;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
    /// ツリーのルートノード群（シェル名前空間ルート・This PC ドライブ・各クラウドルート）を
    /// オーナードロー統一ビュー（tree モード）へ構築する。#480 Phase G-3。
    ///
    /// ネイティブ TreeView の逐次 `insert_item` に代わり、ルートを `TreeItemModel` として
    /// 一括 `set_model` し、返ったノードハンドルへ VirtualPath・実アイコン・（クラウドは）
    /// カスタム SVG アイコンを割り当てる。クラウドルートはロール解決対象から外す (#477)。
    fn build_tree_roots(state: &mut WindowState, tv: &dyn TreeViewOperation) {
        use crate::presentation::icon_helper::get_file_icon_index;

        // 再構築（設定変更等）に備え、旧モデルに紐づくノードの台帳を掃除する。
        // `set_model` でアリーナ index が振り直されるため、古いハンドルを残すと
        // 別ノードへ誤って解決される恐れがある。初回構築時は空なので no-op。
        state.ui.tree_view_state.item_map.clear();
        state.ui.tree_view_state.resolved_role_handles.clear();
        state.ui.tree_view_state.in_flight_expansions.clear();
        state.ui.tree_view_state.in_flight_role_jobs.clear();

        // ルート 1 件分の仕様: 表示名・パス・VirtualPath・初期 iIcon・クラウド(SVG)か。
        struct RootSpec {
            item: FileItem,
            vpath: VirtualPath,
            icon: i32,
            is_cloud: bool,
        }

        // シェルネームスペースのルート（各: parsing_name, フォールバック表示名）。
        let shell_roots: [(&str, String); 4] = [
            // {59031a47-...} は UsersFiles の有効なシェル名前空間 CLSID
            (
                "::{59031a47-3f72-44a7-89c5-5595fe6b30ee}",
                crate::fl!("shell-users-files"),
            ),
            (
                "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
                crate::fl!("shell-this-pc"),
            ),
            (
                "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}",
                crate::fl!("shell-network"),
            ),
            (
                "::{645FF040-5081-101B-9F08-00AA002F954E}",
                crate::fl!("shell-recycle-bin"),
            ),
        ];

        let this_pc_parsing = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let mut specs: Vec<RootSpec> = Vec::new();
        let mut this_pc_idx: Option<usize> = None;

        for (parsing_name, fallback) in &shell_roots {
            let path = std::path::PathBuf::from(parsing_name);
            let display_name = state
                .services
                .shell_fs
                .get_display_name(&path)
                .unwrap_or_else(|| fallback.clone());
            let icon = get_file_icon_index(&path);
            if *parsing_name == this_pc_parsing {
                this_pc_idx = Some(specs.len());
            }
            specs.push(RootSpec {
                item: FileItem::new(display_name, path, FileType::Directory, 0, None, 0),
                vpath: VirtualPath::Shell(parsing_name.to_string()),
                icon,
                is_cloud: false,
            });
        }

        // クラウドルート。設定で有効化されたサービスのみ表示する（#639）。
        // 認証状態は問わず、enabled なサービスは未ログインでも表示する。
        // config 未設定（フィールド欠如）のサービスは有効扱い（既存ユーザーの後方互換）。
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();

        // SVG をカスタムアイコンとして追加する。
        let load_cloud_icon = |res_id: u16| -> i32 {
            match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(res_id, 16, 16)
            {
                Ok(h_icon) => {
                    let idx = tv.add_custom_icon(h_icon);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            }
        };
        if config.sharepoint_enabled() {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-sharepoint"),
                    std::path::PathBuf::from("sharepoint-root://"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from("sharepoint-root://")),
                icon: load_cloud_icon(107),
                is_cloud: true,
            });
        }
        if config.onedrive_enabled() {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-onedrive"),
                    std::path::PathBuf::from("onedrive-root://"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Physical(std::path::PathBuf::from("onedrive-root://")),
                icon: load_cloud_icon(108),
                is_cloud: true,
            });
        }
        if config.google_drive_enabled() {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-google-drive"),
                    std::path::PathBuf::from("gdrive://root"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                },
                icon: load_cloud_icon(109),
                is_cloud: true,
            });
        }
        if config.dropbox_enabled() {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-dropbox"),
                    std::path::PathBuf::from("https://www.dropbox.com/home"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Dropbox {
                    url: "https://www.dropbox.com/home".to_string(),
                },
                icon: load_cloud_icon(111),
                is_cloud: true,
            });
        }
        if config.box_enabled() {
            specs.push(RootSpec {
                item: FileItem::new(
                    crate::fl!("tree-box"),
                    std::path::PathBuf::from("box://0"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
                vpath: VirtualPath::Box {
                    segments: vec![("0".into(), "Box".into())],
                },
                icon: load_cloud_icon(112),
                is_cloud: true,
            });
        }

        // ルートをモデルへ一括投入し、入力順のノードハンドルを得る。
        let roots: Vec<FileItem> = specs.iter().map(|s| s.item.clone()).collect();
        tv.set_model(Box::new(TreeItemModel::new(roots)));
        let root_handles = tv.root_nodes();

        for (node, spec) in root_handles.iter().zip(specs.iter()) {
            if spec.icon >= 0 {
                tv.apply_resolved_icon_for_node(*node, spec.icon);
            }
            state
                .ui
                .tree_view_state
                .item_map
                .insert(*node, spec.vpath.clone());
            // クラウドルートは SVG カスタムアイコン設定済みのためロール解決対象から外す (#477)。
            if spec.is_cloud {
                state.ui.tree_view_state.resolved_role_handles.insert(*node);
            }
        }

        // This PC の直下にドライブを展開済みで追加する。
        if let Some(idx) = this_pc_idx
            && let Some(&this_pc_node) = root_handles.get(idx)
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
            let drive_icons: Vec<i32> = drives
                .iter()
                .map(|d| get_file_icon_index(std::path::Path::new(d)))
                .collect();
            let drive_vpaths: Vec<VirtualPath> = drives
                .iter()
                .map(|d| VirtualPath::Physical(std::path::PathBuf::from(d)))
                .collect();
            let handles = tv.set_children(this_pc_node, drive_items);
            for ((node, vpath), icon) in handles.iter().zip(drive_vpaths).zip(drive_icons) {
                if icon >= 0 {
                    tv.apply_resolved_icon_for_node(*node, icon);
                }
                state.ui.tree_view_state.item_map.insert(*node, vpath);
            }
            tv.expand_node(this_pc_node);
        }
    }

    /// ツリーのルートノードを再構築する（設定変更でクラウドの有効/無効が
    /// 変わったときに呼ぶ）。`build_tree_roots` は `&mut state` と
    /// `&dyn TreeViewOperation` を同時に取るため、view を一旦 take して借用衝突を避ける。
    pub fn rebuild_tree_roots(state: &mut WindowState) {
        if let Some(view) = state.ui.tree_view_state.view.take() {
            Self::build_tree_roots(state, view.as_ref());
            state.ui.tree_view_state.view = Some(view);
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it registers a window class with Win32 API and handles raw pointer operations.
    pub unsafe fn register_window_class(
        instance: HMODULE,
        wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> Result<(), windows::core::Error> {
        let class_name = w!("NextFilerWindow");
        let wc = WNDCLASSW {
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            hInstance: instance.into(),
            lpszClassName: class_name,
            lpfnWndProc: Some(wnd_proc),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void),
            ..Default::default()
        };

        unsafe { RegisterClassW(&wc) };
        Ok(())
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
        let toolbar = Toolbar::new(window, id::DRIVE_BAR);
        let status_bar = StatusBar::new(window, id::STATUS_BAR);
        let tree_view = ItemListView::new_tree(window, id::TREE_VIEW, &state.ui.theme_state.theme);
        // 上書き競合ダイアログをワーカースレッドから表示するための UI 委譲先。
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
        );

        if let Ok(ab) = address_bar {
            // Populate history from history manager
            let history = state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default();
            for h in history.into_iter().rev() {
                let vp = crate::domain::virtual_path::VirtualPath::from_string(&h);
                ab.add_history_display(&vp.address_bar_path(), &h);
            }
            let registered = state.services.registered_folder_manager.get();
            for r in registered {
                let vp = crate::domain::virtual_path::VirtualPath::from_string(&r.path);
                ab.add_history_display(&vp.address_bar_path(), &r.path);
            }
            state.ui.ui_components.address_bar = Some(ab);
        }

        // 即時フィルタ入力欄（#642）。既定は非表示で、`/` でフィルタモードへ入ると表示する。
        if let Ok(fi) = crate::presentation::components::filter_input::FilterInput::new(
            window,
            id::FILTER_INPUT,
        ) {
            state.ui.ui_components.filter_input = Some(fi);
        }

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

            // Create ListView (オーナードロー統一ビュー) for each tab
            for (tab_idx, tab) in pane.tabs.iter_mut().enumerate() {
                if let Ok(lv) = crate::presentation::itemviews::item_list_view::ItemListView::new(
                    window,
                    lv_id,
                    &state.ui.theme_state.theme,
                ) {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    // Set visibility: only active tab is visible
                    let is_active = tab_idx == pane.active_tab_index;
                    boxed_lv.set_visible(is_active);

                    tab.list_view = Some(boxed_lv);
                }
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
            state.ui.ui_components.toolbar = Some(tb);
        }
        if let Ok(sb) = status_bar {
            sb.set_parts(&[-1]);
            let sb_handle = sb.get_handle();
            state.ui.ui_components.status_bar = Some(sb);
            // クラウドアイコンコンポーネントを初期化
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

        state.services.job_manager = Some(job_manager);

        // 初期表示は同期で組み立てる。Concurrent レーンの完了通知は
        // `notifier.set_hwnd` (main_window.rs の `CreateWindowExW` 復帰後) より前に
        // 投入すると HWND=0 で破棄されてしまうため、WM_CREATE 内のここでは
        // `list_current` で同期取得して直接描画する。以降のナビゲーションは非同期。
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let items = state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .navigator
                .list_current()
                .unwrap_or_default();
            // 初期同期表示は list_current（collect_directory）で未整列のため presorted=false。
            let _ = PaneController::apply_items_to_pane(state, pane_index, items, None, false);
        }

        // 初期選択のために同期をリクエスト
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
            let _ = PostMessageW(Some(window), WM_APP + 2, WPARAM(0), LPARAM(0)); // WM_APP_SYNC_TREE = WM_APP + 2
        }

        // Set focus to ListView by default
        if let Some(lv_ref) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv_ref.set_focus();
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(lv_ref.get_handle());
        }

        Ok(())
    }
}
