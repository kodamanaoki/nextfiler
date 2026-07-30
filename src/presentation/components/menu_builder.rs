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
use crate::presentation::theme::ColorTokens;

/// メニュー項目のアイコン（#678）の描き方。色は焼き込みなので**項目の選択状態に依らず 1 色**。
///
/// [`from_tokens`](Self::from_tokens) が唯一の作り方で、ハイコントラストでは `None` を返す
/// （＝アイコンを付けない, #1110）。標準の `TrackPopupMenu` では項目の描画状態を取れず、
/// 選択中の地は OS が敷くため、こちらは色を出し分けられない。
///
/// - ライト/ダーク: 選択中の地は素の地の数階調ずれた淡いグレー（実測: ライト `#F9F9F9`→`#F0F0F0`、
///   ダーク `#2C2C2C`→`#353535`）。`text_primary` のまま 12〜15:1 を保つので 1 色で足りる。
/// - ハイコントラスト: 非選択の地は `COLOR_MENU`、選択中の地は `COLOR_HIGHLIGHT` で、両者は
///   最大限に離れている（砂漠テーマ実測: `text_primary` = `#3D3D3D` on `COLOR_HIGHLIGHT` = `#903909`）。
///   **静的な 1 色ではどちらの状態も満たせない**ため、アイコンを出さない方を採る（見えない
///   アイコンがあるより良い）。本格的な出し分けは #853（自前ポップアップ化）の領分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuIconStyle {
    /// グリフの色。
    pub color: COLORREF,
    /// DPI スケール後のキャンバス寸法（標準メニューアイコンは 96dpi で 16px）。
    pub size_px: i32,
}

impl MenuIconStyle {
    /// カラートークンからアイコンのスタイルを導出する。ハイコントラストでは `None`。
    pub fn from_tokens(tokens: &ColorTokens, size_px: i32) -> Option<Self> {
        if tokens.high_contrast {
            return None;
        }
        Some(Self {
            color: tokens.text_primary,
            size_px,
        })
    }
}

pub struct MenuBuilder {
    pub h_menu: HMENU,
    /// アイテムへ付与したアイコン用 HBITMAP（#678）。メニュー表示中のみ OS が参照するため、
    /// `TrackPopupMenu` の戻り後（=メニュー閉鎖後）に [`Drop`] で解放する。同期表示の
    /// ポップアップ専用。永続メニュー（メニューバー）には使わないこと。
    icons: Vec<HBITMAP>,
    /// アイコン項目の共通スタイル。[`with_icon_style`](Self::with_icon_style) で一度設定する。
    /// `None`（未設定・またはハイコントラスト）なら [`add_icon_item`](Self::add_icon_item) は
    /// 素の項目にフォールバックする。
    icon_style: Option<MenuIconStyle>,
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

    /// アイコン項目（#678）の共通スタイルを設定する。以降 [`add_icon_item`](Self::add_icon_item)
    /// がこの色・寸法でグリフをビットマップ化する。
    ///
    /// `None`（ハイコントラスト, #1110）を渡すとアイコンを付けず、項目は文言・ID・動作の
    /// いずれも変わらないまま素の項目になる。
    pub fn with_icon_style(mut self, style: Option<MenuIconStyle>) -> Self {
        self.icon_style = style;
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
    /// [`with_icon_style`](Self::with_icon_style) が `None`（未設定・ハイコントラスト）のとき、
    /// またはビットマップ生成失敗時は素の [`add_item`](Self::add_item) と同じ見た目に
    /// フォールバックする（動作は不変）。
    pub fn add_icon_item(mut self, id: usize, text: &str, glyph: u16) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        // 項目そのものの追加はアイコンの有無に依らない（ここを下の分岐へ入れると
        // ハイコントラストで項目が消える, #1110）。
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        if let Some(style) = self.icon_style
            && let Some(hbmp) = glyph_icon::render_menu_bitmap(glyph, style.size_px, style.color)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};

    /// ハイコントラスト「砂漠」に近い合成システム配色。`GetSysColor` に依存せず導出規則だけを見る。
    /// `highlight` は Issue #1110 の実測値 `#903909`（COLORREF は 0x00BBGGRR）。
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_FF_FF_FF),
            window_text: COLORREF(0x00_3D_3D_3D),
            highlight: COLORREF(0x00_09_39_90),
            highlight_text: COLORREF(0x00_FF_FF_FF),
            gray_text: COLORREF(0x00_A0_A0_A0),
            hotlight: COLORREF(0x00_00_66_00),
        }
    }

    #[test]
    fn high_contrast_gets_no_menu_icons() {
        // 受け入れ条件の核心: 選択中の地（COLOR_HIGHLIGHT）と非選択の地（COLOR_MENU）が
        // 最大限に離れているハイコントラストでは、静的な 1 色で両状態を満たせないので
        // アイコンを付けない（#1110）。
        let tokens = ColorTokens::high_contrast(high_contrast_sys());
        assert!(tokens.high_contrast);
        assert_eq!(MenuIconStyle::from_tokens(&tokens, 16), None);
    }

    #[test]
    fn light_and_dark_keep_menu_icons_in_text_primary() {
        // ライト/ダークの選択中の地は素の地の数階調ずれた淡いグレー（実測: ライト
        // #F9F9F9→#F0F0F0 で 15.27:1、ダーク #2C2C2C→#353535 で約 12:1）なので、
        // `text_primary` のまま出す。#1110 でここを変えていないことを固定する。
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let style =
                MenuIconStyle::from_tokens(&tokens, 16).expect("ライト/ダークではアイコンを付ける");
            assert_eq!(style.color, tokens.text_primary, "is_dark={is_dark}");
            assert_eq!(style.size_px, 16, "is_dark={is_dark}");
        }
    }

    /// `id` の項目のビットマップと文言を実 `HMENU` から読み出す。
    ///
    /// # Safety
    ///
    /// `h_menu` は生存している `HMENU` で、`id` の項目が存在すること。
    unsafe fn read_item(h_menu: HMENU, id: u32) -> (HBITMAP, String) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemInfoW, GetMenuStringW, MF_BYCOMMAND,
        };
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_BITMAP,
            ..Default::default()
        };
        // SAFETY: mii は cbSize/fMask を設定済み。h_menu と id は呼び出し側が保証する。
        unsafe { GetMenuItemInfoW(h_menu, id, false, &mut mii) }.expect("項目情報が読めること");
        let mut buf = [0u16; 128];
        // SAFETY: buf は書き込み先として十分な長さを持つ。
        let n = unsafe { GetMenuStringW(h_menu, id, Some(&mut buf), MF_BYCOMMAND) };
        (mii.hbmpItem, String::from_utf16_lossy(&buf[..n as usize]))
    }

    #[test]
    fn no_icon_style_still_appends_the_item_unchanged() {
        // 受け入れ条件: アイコンを出さない対処でも項目の文言・ID・個数は変わらない。
        // `add_icon_item` の `AppendMenuW` がアイコン生成の分岐の外にあることを実 HMENU で固定する
        // （中へ移すとハイコントラストで項目そのものが消える）。
        use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetMenuItemCount};
        const ID: usize = 4242;

        for (label, style) in [
            ("hc", None),
            (
                "light",
                MenuIconStyle::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), 16),
            ),
        ] {
            let builder = MenuBuilder::new_popup()
                .expect("HMENU を確保できること")
                .with_icon_style(style)
                .add_icon_item(ID, "開く", crate::presentation::glyph_icon::glyph::OPEN);
            let h_menu = builder.h_menu;
            // SAFETY: builder が生存中なので h_menu と（付いていれば）ビットマップは有効。
            let (hbmp, text) = unsafe { read_item(h_menu, ID as u32) };
            // SAFETY: h_menu は生存している HMENU。
            let count = unsafe { GetMenuItemCount(Some(h_menu)) };

            assert_eq!(count, 1, "{label}: 項目数");
            assert_eq!(text, "開く", "{label}: 文言");
            if style.is_none() {
                assert!(hbmp.is_invalid(), "{label}: ビットマップを付けないこと");
            } else {
                assert!(!hbmp.is_invalid(), "{label}: ビットマップを付けること");
            }

            // Drop がビットマップを解放する。HMENU は Drop の対象外なので自分で破棄する。
            drop(builder);
            // SAFETY: 上で作った HMENU を、以後参照しないので破棄する。
            unsafe {
                let _ = DestroyMenu(h_menu);
            }
        }
    }

    #[test]
    fn icon_size_follows_the_caller_dpi_scale() {
        // 寸法は呼び出し側の DPI スケール後の値をそのまま持つ（200% なら 32px）。
        let tokens = ColorTokens::new(false, AccentColors::DEFAULT);
        for px in [16, 20, 24, 32] {
            let style =
                MenuIconStyle::from_tokens(&tokens, px).expect("ライトではアイコンを付ける");
            assert_eq!(style.size_px, px);
        }
    }
}
