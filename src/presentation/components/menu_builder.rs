use windows::Win32::Foundation::COLORREF;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, HMENU, MENU_ITEM_FLAGS, MENUITEMINFOW, MF_CHECKED,
    MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MIIM_BITMAP, SetMenuItemInfoW,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
};
use windows::core::PCWSTR;

use crate::presentation::glyph_icon;

pub struct MenuBuilder {
    pub h_menu: HMENU,
    /// アイテムへ付与したアイコン用 HBITMAP（#678）。メニュー表示中のみ OS が参照するため、
    /// `TrackPopupMenu` の戻り後（=メニュー閉鎖後）に [`Drop`] で解放する。同期表示の
    /// ポップアップ専用。永続メニュー（メニューバー）には使わないこと。
    icons: Vec<HBITMAP>,
    /// アイコン項目の共通スタイル（色, キャンバス px）。[`with_icon_style`](Self::with_icon_style)
    /// で一度設定する。未設定なら [`add_icon_item`](Self::add_icon_item) は素の項目にフォールバック。
    icon_style: Option<(COLORREF, i32)>,
}

impl MenuBuilder {
    pub fn new_popup() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreatePopupMenu()? };
        Ok(Self {
            h_menu,
            icons: Vec::new(),
            icon_style: None,
        })
    }

    pub fn new_menubar() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreateMenu()? };
        Ok(Self {
            h_menu,
            icons: Vec::new(),
            icon_style: None,
        })
    }

    /// アイコン項目（#678）の共通スタイルを設定する。`color` はテーマ追従色（`text_primary`）、
    /// `icon_px` は DPI スケール後のキャンバス寸法（標準メニューアイコンは 96dpi で 16px）。
    /// 以降 [`add_icon_item`](Self::add_icon_item) がこの色・寸法でグリフをビットマップ化する。
    pub fn with_icon_style(mut self, color: COLORREF, icon_px: i32) -> Self {
        self.icon_style = Some((color, icon_px));
        self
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

    /// 左端に Fluent グリフ（#672）のアイコンを表示するメニュー項目を追加する（#678）。
    /// [`with_icon_style`](Self::with_icon_style) 未設定時、またはビットマップ生成失敗時は
    /// 素の [`add_item`](Self::add_item) と同じ見た目にフォールバックする（動作は不変）。
    pub fn add_icon_item(mut self, id: usize, text: &str, glyph: u16) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        if let Some((color, icon_px)) = self.icon_style
            && let Some(hbmp) = glyph_icon::render_menu_bitmap(glyph, icon_px, color)
        {
            unsafe {
                let mii = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_BITMAP,
                    hbmpItem: hbmp,
                    ..Default::default()
                };
                // fByPosition = FALSE のため item はコマンド ID で指定する。
                let _ = SetMenuItemInfoW(self.h_menu, id as u32, false, &mii);
            }
            self.icons.push(hbmp);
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

    pub fn add_submenu(mut self, mut submenu: MenuBuilder, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_POPUP.0),
                submenu.h_menu.0 as usize,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        // サブメニューのアイコン所有権を親へ移す（寿命を親の Drop まで延長）。移譲後の
        // submenu は空の icons を持って通常どおり drop する（HMENU は親が所有・破棄）。
        self.icons.append(&mut submenu.icons);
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

impl Drop for MenuBuilder {
    fn drop(&mut self) {
        // アイコン用 HBITMAP を解放する。HMENU 自体は呼び出し側が `build()` +
        // `DestroyMenu` で破棄する（Drop では触れない）。同期ポップアップ表示のため、
        // ここに到達する時点でメニューは既に閉じておりビットマップは不要。
        for &b in &self.icons {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
    }
}
