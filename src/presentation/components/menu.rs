use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::SetMenu;

// Menu Command IDs
pub const IDM_FILE_OPEN: usize = 100;
pub const IDM_FILE_EXIT: usize = 101;
pub const IDM_DIR_NEW: usize = 111;
pub const IDM_TOGGLE_REGISTERED_FOLDER: usize = 112;
pub const IDM_SHOW_REGISTERED_FOLDER_DIALOG: usize = 113;
pub const IDM_TOGGLE_REGISTERED_FOLDER_ITEM: usize = 114;
/// リスト選択フォルダーをピン留めにトグル追加/解除（#657）。
pub const IDM_TOGGLE_PINNED_ITEM: usize = 115;
/// ツリーのピンノードをピン留め解除（#657）。
pub const IDM_UNPIN: usize = 116;
pub const IDM_EDIT_COPY: usize = 121;
pub const IDM_EDIT_MOVE: usize = 122;
pub const IDM_EDIT_DELETE: usize = 123;
pub const IDM_EDIT_RENAME: usize = 124;
pub const IDM_EDIT_SELECT_ALL: usize = 125;
pub const IDM_EDIT_UNDO: usize = 129;
pub const IDM_EDIT_REDO: usize = 130;
pub const IDM_VIEW_REFRESH: usize = 131;
pub const IDM_VIEW_TREE: usize = 132;
/// コンテンツペインを詳細/グリッド（大アイコン）表示でトグルする（#535）。
pub const IDM_VIEW_GRID: usize = 135;
/// 隠しファイル（`FILE_ATTRIBUTE_HIDDEN`）の表示/非表示をトグルする（#835）。フォルダー単位で
/// `ViewProperties.show_hidden`（#478 経路）へ永続化する。
pub const IDM_VIEW_SHOW_HIDDEN: usize = 136;
/// 列ヘッダー右クリックの「表示する列」メニュー項目（#836）。詳細表示の各列の表示/非表示を
/// トグルし、フォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
/// Name 列は必須のため無効項目（チェック済・トグル不可）として表示する。
pub const IDM_VIEW_COL_NAME: usize = 137;
pub const IDM_VIEW_COL_SIZE: usize = 138;
pub const IDM_VIEW_COL_TYPE: usize = 139;
pub const IDM_VIEW_COL_MODIFIED: usize = 140;
/// 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485・
/// Dolphin ApplyViewPropsJob 相当）。「表示」メニューとファイル一覧の右クリックから呼ぶ。
pub const IDM_VIEW_APPLY_VIEWPROPS: usize = 141;
/// プレビューペインの表示切替（#795）。右ドッキングのプレビュー領域を ON/OFF する。
pub const IDM_VIEW_PREVIEW: usize = 142;
/// 親フォルダーへ移動（#677）。コマンドバーの「上へ」とコマンドパレットから呼ぶ。
/// メニューバーには載せない（Backspace と重複するため）。
pub const IDM_NAV_UP: usize = 134;
/// Omnibar 検索モード起動（#649）。メニューバーには載せず、コマンドパレット（#42）から呼ぶ。
pub const IDM_OMNIBAR_SEARCH: usize = 133;
pub const IDM_SETTINGS_OPEN: usize = 161;
pub const IDM_NET_M365_LOGIN: usize = 151;
pub const IDM_NET_M365_LOGOUT: usize = 152;
pub const IDM_NET_ODP_LOGIN: usize = 155;
pub const IDM_NET_ODP_LOGOUT: usize = 156;
pub const IDM_NET_SMB_CONNECT: usize = 157;
pub const IDM_NET_SMB_CONNECTIONS: usize = 158;
pub const IDM_NET_GD_LOGIN: usize = 162;
pub const IDM_NET_GD_LOGOUT: usize = 163;
pub const IDM_CLOUD_MANAGE: usize = 164;
pub const IDM_NET_DROPBOX_LOGIN: usize = 165;
pub const IDM_NET_DROPBOX_LOGOUT: usize = 166;
pub const IDM_NET_BOX_LOGIN: usize = 167;
pub const IDM_NET_BOX_LOGOUT: usize = 168;
pub const IDM_HELP_ABOUT: usize = 191;

// Context Menu Specific IDs
pub const IDM_FILE_PROPERTIES: usize = 104;
pub const IDM_EDIT_CUT: usize = 126;
// pub const IDM_EDIT_PASTE: usize = 127;
pub const IDM_EDIT_RESTORE: usize = 128;

pub fn create_menu(window: HWND) -> Result<(), windows::core::Error> {
    use crate::presentation::components::menu_builder::MenuBuilder;
    unsafe {
        let mut builder = MenuBuilder::new_menubar()?;

        // 1. File (ファイル)
        let mut file_menu = MenuBuilder::new_popup()?;
        file_menu = file_menu.add_item(IDM_FILE_EXIT, &crate::fl!("menu-file-exit"));
        builder = builder.add_submenu(file_menu, &crate::fl!("menu-file"));

        // 2. Directory (ディレクトリ)
        let mut dir_menu = MenuBuilder::new_popup()?;
        dir_menu = dir_menu
            .add_item(IDM_DIR_NEW, &crate::fl!("menu-dir-new"))
            .add_separator()
            .add_item(
                IDM_TOGGLE_REGISTERED_FOLDER,
                &crate::fl!("menu-register-folder"),
            )
            .add_item(
                IDM_SHOW_REGISTERED_FOLDER_DIALOG,
                &crate::fl!("menu-show-registered-folders"),
            );
        builder = builder.add_submenu(dir_menu, &crate::fl!("menu-dir"));

        // 3. Network (ネットワーク)
        let mut net_menu = MenuBuilder::new_popup()?;
        net_menu = net_menu
            .add_item(IDM_NET_SMB_CONNECT, &crate::fl!("menu-smb-connect"))
            .add_item(IDM_NET_SMB_CONNECTIONS, &crate::fl!("menu-smb-connections"))
            .add_separator()
            .add_item(IDM_NET_M365_LOGIN, &crate::fl!("menu-microsoft365-login"))
            .add_item(
                IDM_NET_ODP_LOGIN,
                &crate::fl!("menu-onedrive-personal-login"),
            )
            .add_item(IDM_NET_GD_LOGIN, &crate::fl!("menu-google-drive-login"))
            .add_item(IDM_NET_DROPBOX_LOGIN, &crate::fl!("menu-dropbox-login"))
            .add_item(IDM_NET_BOX_LOGIN, &crate::fl!("menu-box-login"))
            .add_separator()
            .add_item(IDM_CLOUD_MANAGE, &crate::fl!("menu-cloud-manage"));
        builder = builder.add_submenu(net_menu, &crate::fl!("menu-network"));

        // 4. Edit (編集)
        let mut edit_menu = MenuBuilder::new_popup()?;
        edit_menu = edit_menu
            .add_item(IDM_EDIT_UNDO, &crate::fl!("menu-edit-undo"))
            .add_item(IDM_EDIT_REDO, &crate::fl!("menu-edit-redo"))
            .add_separator()
            .add_item(IDM_EDIT_COPY, &crate::fl!("menu-edit-copy"))
            .add_item(IDM_EDIT_MOVE, &crate::fl!("menu-edit-move"))
            .add_item(IDM_EDIT_DELETE, &crate::fl!("menu-edit-delete"))
            .add_item(IDM_EDIT_RENAME, &crate::fl!("menu-edit-rename"))
            .add_separator()
            .add_item(IDM_EDIT_SELECT_ALL, &crate::fl!("menu-edit-select-all"));
        builder = builder.add_submenu(edit_menu, &crate::fl!("menu-edit"));

        // 4. View (表示)
        let mut view_menu = MenuBuilder::new_popup()?;
        view_menu = view_menu
            .add_item(IDM_VIEW_REFRESH, &crate::fl!("menu-view-refresh"))
            .add_item(IDM_VIEW_TREE, &crate::fl!("menu-view-tree"))
            .add_item(IDM_VIEW_GRID, &crate::fl!("menu-view-grid"))
            .add_item(IDM_VIEW_SHOW_HIDDEN, &crate::fl!("menu-view-show-hidden"))
            .add_item(IDM_VIEW_PREVIEW, &crate::fl!("menu-view-preview"))
            .add_separator()
            .add_item(
                IDM_VIEW_APPLY_VIEWPROPS,
                &crate::fl!("menu-view-apply-viewprops"),
            );
        builder = builder.add_submenu(view_menu, &crate::fl!("menu-view"));

        // 5. Tools (ツール)
        let tools_menu = MenuBuilder::new_popup()?;
        builder = builder.add_submenu(tools_menu, &crate::fl!("menu-tools"));

        // 6. Settings (設定)
        let mut settings_menu = MenuBuilder::new_popup()?;
        settings_menu =
            settings_menu.add_item(IDM_SETTINGS_OPEN, &crate::fl!("menu-settings-open"));
        builder = builder.add_submenu(settings_menu, &crate::fl!("menu-settings"));

        // 7. Help (ヘルプ)
        let mut help_menu = MenuBuilder::new_popup()?;
        help_menu = help_menu.add_item(IDM_HELP_ABOUT, &crate::fl!("menu-help-about"));
        builder = builder.add_submenu(help_menu, &crate::fl!("menu-help"));

        SetMenu(window, Some(builder.build()))?;
    }
    Ok(())
}
