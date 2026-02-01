use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, MF_POPUP, MF_SEPARATOR, MF_STRING, SetMenu,
};
use windows::core::PCWSTR;

// Menu Command IDs
pub const IDM_FILE_OPEN: usize = 100;
pub const IDM_FILE_EXIT: usize = 101;
pub const IDM_DIR_NEW: usize = 111;
pub const IDM_EDIT_COPY: usize = 121;
pub const IDM_EDIT_MOVE: usize = 122;
pub const IDM_EDIT_DELETE: usize = 123;
pub const IDM_EDIT_RENAME: usize = 124;
pub const IDM_EDIT_SELECT_ALL: usize = 125;
pub const IDM_VIEW_REFRESH: usize = 131;
pub const IDM_VIEW_TREE: usize = 132;
pub const IDM_SETTINGS_THEME_SYSTEM: usize = 141;
pub const IDM_SETTINGS_THEME_LIGHT: usize = 142;
pub const IDM_SETTINGS_THEME_DARK: usize = 143;
pub const IDM_HELP_ABOUT: usize = 191;

// Context Menu Specific IDs
pub const IDM_FILE_PROPERTIES: usize = 104;
pub const IDM_EDIT_CUT: usize = 126;
// pub const IDM_EDIT_PASTE: usize = 127;

pub fn create_menu(window: HWND) -> Result<(), windows::core::Error> {
    unsafe {
        let h_menu = CreateMenu()?;

        // 1. File (ファイル)
        let h_file_menu = CreatePopupMenu()?;
        let text_exit = crate::fl!("menu-file-exit");
        let wide_exit = windows::core::HSTRING::from(&text_exit);
        AppendMenuW(
            h_file_menu,
            MF_STRING,
            IDM_FILE_EXIT,
            PCWSTR(wide_exit.as_ptr()),
        )?;

        let text_file = crate::fl!("menu-file");
        let wide_file = windows::core::HSTRING::from(&text_file);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_file_menu.0 as usize,
            PCWSTR(wide_file.as_ptr()),
        )?;

        // 2. Directory (ディレクトリ)
        let h_dir_menu = CreatePopupMenu()?;
        let text_new = crate::fl!("menu-dir-new");
        let wide_new = windows::core::HSTRING::from(&text_new);
        AppendMenuW(
            h_dir_menu,
            MF_STRING,
            IDM_DIR_NEW,
            PCWSTR(wide_new.as_ptr()),
        )?;

        let text_dir = crate::fl!("menu-dir");
        let wide_dir = windows::core::HSTRING::from(&text_dir);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_dir_menu.0 as usize,
            PCWSTR(wide_dir.as_ptr()),
        )?;

        // 3. Edit (編集)
        let h_edit_menu = CreatePopupMenu()?;
        let text_copy = crate::fl!("menu-edit-copy");
        let wide_copy = windows::core::HSTRING::from(&text_copy);
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_COPY,
            PCWSTR(wide_copy.as_ptr()),
        )?;

        let text_move = crate::fl!("menu-edit-move");
        let wide_move = windows::core::HSTRING::from(&text_move);
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_MOVE,
            PCWSTR(wide_move.as_ptr()),
        )?;

        let text_delete = crate::fl!("menu-edit-delete");
        let wide_delete = windows::core::HSTRING::from(&text_delete);
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_DELETE,
            PCWSTR(wide_delete.as_ptr()),
        )?;

        let text_rename = crate::fl!("menu-edit-rename");
        let wide_rename = windows::core::HSTRING::from(&text_rename);
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_RENAME,
            PCWSTR(wide_rename.as_ptr()),
        )?;

        AppendMenuW(h_edit_menu, MF_SEPARATOR, 0, PCWSTR::null())?;

        let text_select_all = crate::fl!("menu-edit-select-all");
        let wide_select_all = windows::core::HSTRING::from(&text_select_all);
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_SELECT_ALL,
            PCWSTR(wide_select_all.as_ptr()),
        )?;

        let text_edit = crate::fl!("menu-edit");
        let wide_edit = windows::core::HSTRING::from(&text_edit);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_edit_menu.0 as usize,
            PCWSTR(wide_edit.as_ptr()),
        )?;

        // 4. View (表示)
        let h_view_menu = CreatePopupMenu()?;
        let text_refresh = crate::fl!("menu-view-refresh");
        let wide_refresh = windows::core::HSTRING::from(&text_refresh);
        AppendMenuW(
            h_view_menu,
            MF_STRING,
            IDM_VIEW_REFRESH,
            PCWSTR(wide_refresh.as_ptr()),
        )?;

        let text_tree = crate::fl!("menu-view-tree");
        let wide_tree = windows::core::HSTRING::from(&text_tree);
        AppendMenuW(
            h_view_menu,
            MF_STRING,
            IDM_VIEW_TREE,
            PCWSTR(wide_tree.as_ptr()),
        )?;

        let text_view = crate::fl!("menu-view");
        let wide_view = windows::core::HSTRING::from(&text_view);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_view_menu.0 as usize,
            PCWSTR(wide_view.as_ptr()),
        )?;

        // 5. Tools (ツール)
        let h_tools_menu = CreatePopupMenu()?;
        // Placeholder
        let text_tools = crate::fl!("menu-tools");
        let wide_tools = windows::core::HSTRING::from(&text_tools);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_tools_menu.0 as usize,
            PCWSTR(wide_tools.as_ptr()),
        )?;

        // 6. Settings (設定)
        let h_settings_menu = CreateMenu()?;
        let h_theme_menu = CreatePopupMenu()?;

        let text_theme_system = crate::fl!("menu-settings-theme-system");
        let wide_theme_system = windows::core::HSTRING::from(&text_theme_system);
        AppendMenuW(
            h_theme_menu,
            MF_STRING,
            IDM_SETTINGS_THEME_SYSTEM,
            PCWSTR(wide_theme_system.as_ptr()),
        )?;

        let text_theme_light = crate::fl!("menu-settings-theme-light");
        let wide_theme_light = windows::core::HSTRING::from(&text_theme_light);
        AppendMenuW(
            h_theme_menu,
            MF_STRING,
            IDM_SETTINGS_THEME_LIGHT,
            PCWSTR(wide_theme_light.as_ptr()),
        )?;

        let text_theme_dark = crate::fl!("menu-settings-theme-dark");
        let wide_theme_dark = windows::core::HSTRING::from(&text_theme_dark);
        AppendMenuW(
            h_theme_menu,
            MF_STRING,
            IDM_SETTINGS_THEME_DARK,
            PCWSTR(wide_theme_dark.as_ptr()),
        )?;

        let text_theme = crate::fl!("menu-settings-theme");
        let wide_theme = windows::core::HSTRING::from(&text_theme);
        AppendMenuW(
            h_settings_menu,
            MF_POPUP,
            h_theme_menu.0 as usize,
            PCWSTR(wide_theme.as_ptr()),
        )?;

        let text_settings = crate::fl!("menu-settings");
        let wide_settings = windows::core::HSTRING::from(&text_settings);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_settings_menu.0 as usize,
            PCWSTR(wide_settings.as_ptr()),
        )?;

        // 7. Help (ヘルプ)
        let h_help_menu = CreatePopupMenu()?;
        let text_about = crate::fl!("menu-help-about");
        let wide_about = windows::core::HSTRING::from(&text_about);
        AppendMenuW(
            h_help_menu,
            MF_STRING,
            IDM_HELP_ABOUT,
            PCWSTR(wide_about.as_ptr()),
        )?;

        let text_help = crate::fl!("menu-help");
        let wide_help = windows::core::HSTRING::from(&text_help);
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_help_menu.0 as usize,
            PCWSTR(wide_help.as_ptr()),
        )?;

        SetMenu(window, Some(h_menu))?;
    }
    Ok(())
}
