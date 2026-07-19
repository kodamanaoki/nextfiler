use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, HMENU, MENU_ITEM_FLAGS, MF_CHECKED, MF_DISABLED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
};
use windows::core::PCWSTR;

pub struct MenuBuilder {
    pub h_menu: HMENU,
}

impl MenuBuilder {
    pub fn new_popup() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreatePopupMenu()? };
        Ok(Self { h_menu })
    }

    pub fn new_menubar() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreateMenu()? };
        Ok(Self { h_menu })
    }

    pub fn add_item(self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self
    }

    /// チェック可能な項目を追加する（#836 の列表示トグル等）。`checked` が真なら先頭にチェック
    /// マークを付ける。`enabled` が偽なら灰色表示・選択不可にする（必須項目を「チェック済だが
    /// 外せない」状態で見せる用途）。
    pub fn add_check_item(self, id: usize, text: &str, checked: bool, enabled: bool) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        let mut flags = MF_STRING.0;
        if checked {
            flags |= MF_CHECKED.0;
        }
        if !enabled {
            flags |= MF_GRAYED.0 | MF_DISABLED.0;
        }
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(flags),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self
    }

    pub fn add_disabled_item(self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0 | MF_GRAYED.0 | MF_DISABLED.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self
    }

    pub fn add_submenu(self, submenu: MenuBuilder, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_POPUP.0),
                submenu.h_menu.0 as usize,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self
    }

    pub fn add_separator(self) -> Self {
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_SEPARATOR.0),
                0,
                PCWSTR::null(),
            );
        }
        self
    }

    pub fn build(self) -> HMENU {
        self.h_menu
    }

    /// Track the popup menu at the specified coordinates.
    pub fn show_popup(&self, window: HWND, x: i32, y: i32) -> Result<usize, windows::core::Error> {
        let cmd = unsafe {
            TrackPopupMenu(
                self.h_menu,
                TRACK_POPUP_MENU_FLAGS(
                    (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON)
                        .0,
                ),
                x,
                y,
                Some(0),
                window,
                None,
            )
        };
        Ok(cmd.0 as usize)
    }
}
