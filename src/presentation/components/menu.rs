use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, MF_POPUP, MF_SEPARATOR, MF_STRING, SetMenu,
};
use windows::core::{PCWSTR, w};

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
        AppendMenuW(h_file_menu, MF_STRING, IDM_FILE_EXIT, w!("終了(&X)"))?;
        AppendMenuW(h_menu, MF_POPUP, h_file_menu.0 as usize, w!("ファイル(&F)"))?;

        // 2. Directory (ディレクトリ)
        let h_dir_menu = CreatePopupMenu()?;
        AppendMenuW(h_dir_menu, MF_STRING, IDM_DIR_NEW, w!("新規作成(&N)"))?;
        AppendMenuW(
            h_menu,
            MF_POPUP,
            h_dir_menu.0 as usize,
            w!("ディレクトリ(&D)"),
        )?;

        // 3. Edit (編集)
        let h_edit_menu = CreatePopupMenu()?;
        AppendMenuW(h_edit_menu, MF_STRING, IDM_EDIT_COPY, w!("コピー(&C)"))?;
        AppendMenuW(h_edit_menu, MF_STRING, IDM_EDIT_MOVE, w!("移動(&M)"))?;
        AppendMenuW(h_edit_menu, MF_STRING, IDM_EDIT_DELETE, w!("削除(&D)"))?;
        AppendMenuW(h_edit_menu, MF_STRING, IDM_EDIT_RENAME, w!("名前変更(&R)"))?;
        AppendMenuW(h_edit_menu, MF_SEPARATOR, 0, PCWSTR::null())?;
        AppendMenuW(
            h_edit_menu,
            MF_STRING,
            IDM_EDIT_SELECT_ALL,
            w!("すべて選択(&A)"),
        )?;
        AppendMenuW(h_menu, MF_POPUP, h_edit_menu.0 as usize, w!("編集(&E)"))?;

        // 4. View (表示)
        let h_view_menu = CreatePopupMenu()?;
        AppendMenuW(
            h_view_menu,
            MF_STRING,
            IDM_VIEW_REFRESH,
            w!("最新の情報に更新(&R)"),
        )?;
        AppendMenuW(h_menu, MF_POPUP, h_view_menu.0 as usize, w!("表示(&V)"))?;

        // 5. Tools (ツール)
        let h_tools_menu = CreatePopupMenu()?;
        // Placeholder
        AppendMenuW(h_menu, MF_POPUP, h_tools_menu.0 as usize, w!("ツール(&T)"))?;

        // 6. Settings (設定)
        let h_settings_menu = CreatePopupMenu()?;
        // Placeholder
        AppendMenuW(h_menu, MF_POPUP, h_settings_menu.0 as usize, w!("設定(&S)"))?;

        // 7. Help (ヘルプ)
        let h_help_menu = CreatePopupMenu()?;
        AppendMenuW(
            h_help_menu,
            MF_STRING,
            IDM_HELP_ABOUT,
            w!("バージョン情報(&A)"),
        )?;
        AppendMenuW(h_menu, MF_POPUP, h_help_menu.0 as usize, w!("ヘルプ(&H)"))?;

        SetMenu(window, h_menu)?;
    }
    Ok(())
}
