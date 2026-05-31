use crate::application::job_manager::JobManager;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TreeViewOperation,
};
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::components::treeview::TreeView;
use crate::presentation::windows::window_state::{WindowState, pane_controller::PaneController};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW, RegisterClassW, WNDCLASSW};
use windows::core::w;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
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
        let tree_view = TreeView::new(window, id::TREE_VIEW);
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
            // シェルネームスペースのルートフォルダーを順番に追加する
            // 各エントリ: (parsing_name, フォールバック表示名)
            let shell_roots: Vec<(&str, String)> = vec![
                // {59031a47-...} は UsersFiles の有効なシェル名前空間 CLSID
                // TODO: シェルはフォルダーアイコンを返すが、将来は shell32.dll / imageres.dll から
                //       ユーザーを示す専用アイコンに変更する。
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

            let mut h_pc = 0isize;
            for (parsing_name, fallback) in &shell_roots {
                let path = std::path::PathBuf::from(parsing_name);
                let display_name = state
                    .services
                    .shell_fs
                    .get_display_name(&path)
                    .unwrap_or_else(|| fallback.clone());
                let icon_index = crate::presentation::icon_helper::get_file_icon_index(&path);
                let h_item = tv.insert_item(&display_name, None, 0, icon_index);
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(h_item, VirtualPath::Shell(parsing_name.to_string()));
                tv.insert_item("", Some(h_item), 0, -1);

                if *parsing_name == "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" {
                    h_pc = h_item;
                }
            }

            // PC の直下にドライブを展開済みで追加する
            if h_pc != 0 {
                // 先に挿入したダミーを削除してからドライブを追加する
                let h_dummy = tv.get_child(h_pc);
                if h_dummy != 0 {
                    tv.delete_item(h_dummy);
                }
                if let Ok(drives) = state.services.file_system.list_drives() {
                    for drive in drives {
                        let path = std::path::Path::new(&drive);
                        let icon_index =
                            crate::presentation::icon_helper::get_file_icon_index(path);
                        let h_drive = tv.insert_item(&drive, Some(h_pc), 0, icon_index);
                        state
                            .ui
                            .tree_view_state
                            .item_map
                            .insert(h_drive, VirtualPath::Physical(path.to_path_buf()));
                        tv.insert_item("", Some(h_drive), 0, -1);
                    }
                }
                tv.expand(h_pc);
            }

            // SharePoint 親ノードを追加する（認証状態を問わず常に表示）
            let sp_label = crate::fl!("tree-sharepoint");
            let sp_icon = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
                107, 16, 16,
            ) {
                Ok(h_icon) => {
                    let idx = tv.add_icon_to_list(h_icon);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            };
            let h_sp = tv.insert_item(&sp_label, None, 0, sp_icon);
            state.ui.tree_view_state.item_map.insert(
                h_sp,
                VirtualPath::Physical(std::path::PathBuf::from("sharepoint-root://")),
            );
            // SVG カスタムアイコン設定済みなのでロール解決対象から外す (#477)。
            state.ui.tree_view_state.resolved_role_handles.insert(h_sp);
            tv.insert_item("", Some(h_sp), 0, -1);

            // OneDrive 親ノードを追加する（認証状態を問わず常に表示）
            let od_label = crate::fl!("tree-onedrive");
            let od_icon = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
                108, 16, 16,
            ) {
                Ok(h_icon) => {
                    let idx = tv.add_icon_to_list(h_icon);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            };
            let h_od = tv.insert_item(&od_label, None, 0, od_icon);
            state.ui.tree_view_state.item_map.insert(
                h_od,
                VirtualPath::Physical(std::path::PathBuf::from("onedrive-root://")),
            );
            state.ui.tree_view_state.resolved_role_handles.insert(h_od);
            tv.insert_item("", Some(h_od), 0, -1);

            // Google Drive 親ノードを追加する（認証状態を問わず常に表示）
            let gd_label = crate::fl!("tree-google-drive");
            let gd_icon = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
                109, 16, 16,
            ) {
                Ok(h_icon) => {
                    let idx = tv.add_icon_to_list(h_icon);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            };
            let h_gd = tv.insert_item(&gd_label, None, 0, gd_icon);
            state.ui.tree_view_state.item_map.insert(
                h_gd,
                VirtualPath::GoogleDrive {
                    segments: vec![("root".into(), "Google Drive".into())],
                },
            );
            state.ui.tree_view_state.resolved_role_handles.insert(h_gd);
            tv.insert_item("", Some(h_gd), 0, -1);

            // Dropbox 親ノードを追加する（認証状態を問わず常に表示）
            let db_label = crate::fl!("tree-dropbox");
            let db_icon = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
                111, 16, 16,
            ) {
                Ok(h_icon) => {
                    let idx = tv.add_icon_to_list(h_icon);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h_icon);
                    }
                    idx
                }
                Err(_) => -1,
            };
            let h_db = tv.insert_item(&db_label, None, 0, db_icon);
            state.ui.tree_view_state.item_map.insert(
                h_db,
                VirtualPath::Dropbox {
                    url: "https://www.dropbox.com/home".to_string(),
                },
            );
            state.ui.tree_view_state.resolved_role_handles.insert(h_db);
            tv.insert_item("", Some(h_db), 0, -1);

            state.ui.tree_view_state.view = Some(tv);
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
            let _ = PaneController::apply_items_to_pane(state, pane_index, items, None);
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
