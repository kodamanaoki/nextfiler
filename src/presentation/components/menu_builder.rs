use windows::Win32::Foundation::COLORREF;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, HMENU, IDC_ARROW, LoadCursorW, MENU_ITEM_FLAGS,
    MENUITEMINFOW, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MIIM_BITMAP, SetCursor, SetMenuItemInfoW, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
    TrackPopupMenuEx,
};
use windows::core::PCWSTR;

use crate::presentation::components::popup_menu::{
    self, LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind,
};
use crate::presentation::glyph_icon;
use crate::presentation::theme::ColorTokens;

/// 動的に並べる項目 1 件のラベル（#1410 / #1919）。先頭 9 件に数字キーのアクセラレータを付ける。
///
/// 自前ポップアップは `DT_HIDEPREFIX` で描くので `&` は画面に出ず、「`1 作業中`」のように番号
/// だけが見える。**10 件目以降に番号を振らない**のは、`10` の 1 打鍵目が `1` と区別できず先頭
/// 9 件と取り合いになるため（打鍵で即決まる範囲だけを番号にする）。
///
/// **名前の中の `&` は `&&` へ逃がす。** 逃がさないと名前の一部が画面から消え（`A&B` → `AB`）、
/// 消えた文字がそのままアクセラレータとして横取りされる。ここへ渡るのはタグ名や外部アプリの
/// コマンドライン前置きなど**利用者が書いた文字列**なので、`&` は普通に入りうる。
///
/// 番号を付けない側の項目は `&` を持たないため、アクセラレータは
/// [`mnemonic`](crate::presentation::components::popup_menu::layout) の既定どおり名前の先頭
/// 文字になる（従来のサブメニューと同じ）。
pub fn numbered_label(index: usize, name: &str) -> String {
    let escaped = name.replace('&', "&&");
    match index {
        0..=8 => format!("&{} {escaped}", index + 1),
        _ => escaped,
    }
}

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

/// メニューを組み立てる。
///
/// # `HMENU` と項目モデルの二重帳簿（#853）
///
/// 各 `add_*` は従来どおり `HMENU` へ `AppendMenuW` すると同時に、同じ内容を
/// [`items`](Self::items) へ [`PopupItem`] として積む。ポップアップ表示（[`show_popup`](Self::show_popup)）は
/// [`with_style`](Self::with_style) が与えられていればモデルのほうを自前描画で出し、
/// 与えられていなければ `HMENU` を `TrackPopupMenu` へ渡す。
///
/// `HMENU` を残しているのは、**シェルの `IContextMenu` が `HMENU` へ直接項目を埋める**（#797）
/// のと、メニューバー（[`new_menubar`](Self::new_menubar)）が `HMENU` そのものを OS へ渡すため。
/// どちらもモデルでは代替できない。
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
    /// 自前ポップアップ（#853）用の項目モデル。`HMENU` と同じ並び・同じ id を持つ。
    items: Vec<PopupItem>,
    /// 自前ポップアップの配色・DPI。`None` なら標準メニューで表示する。
    style: Option<MenuPopupStyle>,
    /// 中身を OS が `HMENU` へ埋めたか（[`mark_os_populated`](Self::mark_os_populated)）。
    os_populated: bool,
    /// 遅延サブメニュー（#1359）の中身の供給側（[`with_lazy_source`](Self::with_lazy_source)）。
    lazy_source: Option<std::rc::Rc<dyn LazySubmenuSource>>,
    /// ポップアップが覆ってはいけない画面矩形（[`with_exclude`](Self::with_exclude), #2558）。
    exclude: Option<RECT>,
}

impl MenuBuilder {
    pub fn new_popup() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreatePopupMenu()? };
        Ok(Self::wrap(h_menu))
    }

    pub fn new_menubar() -> Result<Self, windows::core::Error> {
        let h_menu = unsafe { CreateMenu()? };
        Ok(Self::wrap(h_menu))
    }

    fn wrap(h_menu: HMENU) -> Self {
        Self {
            h_menu,
            icons: Vec::new(),
            icon_style: None,
            items: Vec::new(),
            style: None,
            os_populated: false,
            lazy_source: None,
            exclude: None,
        }
    }

    /// 自前ポップアップ（#853）で表示するためのテーマを与える。
    ///
    /// 設定しなければ従来どおり `TrackPopupMenu` で表示する（見た目は OS 標準のまま）。
    /// サブメニューへは [`add_submenu`](Self::add_submenu) 経由で親のスタイルが使われるため、
    /// 親にだけ与えればよい。
    pub fn with_style(mut self, style: MenuPopupStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// 遅延サブメニュー（[`add_lazy_submenu`](Self::add_lazy_submenu), #1359）の中身の供給側を
    /// 与える。**ルートのビルダーにだけ**与える（[`show_popup`](Self::show_popup) が使うのは
    /// ルートのもの。[`add_submenu`](Self::add_submenu) で挿した子のものは引き継がない）。
    pub fn with_lazy_source(mut self, source: std::rc::Rc<dyn LazySubmenuSource>) -> Self {
        self.lazy_source = Some(source);
        self
    }

    /// ポップアップが覆ってはいけない画面矩形を与える（#2558。`TPMPARAMS.rcExclude` 相当）。
    ///
    /// 押したコントロールの下端へ出すドロップダウンが、そのコントロールの画面矩形を渡す。
    /// 下に収まらず上へ反転するときに、anchor ではなくこの矩形の上端の上へ出す。渡さないと
    /// ポップアップがコントロールに重なり、押下で開く経路では開いた押下の離しが項目を実行する。
    /// カーソル位置へ出すメニューは与えない。
    pub fn with_exclude(mut self, rect: RECT) -> Self {
        self.exclude = Some(rect);
        self
    }

    /// このメニューの中身を **OS が `HMENU` へ直接埋めた**ことを示す（#797 のシェルメニュー）。
    ///
    /// 項目モデルを持たないので自前描画では出せない。[`add_submenu`](Self::add_submenu) で
    /// 親へ挿すと、そのサブメニューだけ `TrackPopupMenu` で開く経路になる。
    pub fn mark_os_populated(mut self) -> Self {
        self.os_populated = true;
        self
    }

    /// モデルへ 1 項目積む。`HMENU` への追加と対で必ず呼ぶ。
    fn push(&mut self, label: &str, glyph: Option<u16>, enabled: bool, checked: bool, id: usize) {
        self.items.push(PopupItem {
            label: label.to_string(),
            glyph,
            enabled,
            checked,
            kind: PopupItemKind::Command { id },
        });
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

    pub fn add_item(mut self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.push(text, None, true, false, id);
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
        // モデルへは `icon_style` に関わらずグリフを積む。自前ポップアップ（#853）は項目の
        // 状態ごとに色を出し分けられるので、ハイコントラストでもアイコンを落とす必要が無い
        // （落としていたのは 1 色しか置けない標準メニューの制約, #1110）。
        self.push(text, Some(glyph), true, false, id);
        self
    }

    /// チェック可能な項目を追加する（#836 の列表示トグル等）。`checked` が真なら先頭にチェック
    /// マークを付ける。`enabled` が偽なら灰色表示・選択不可にする（必須項目を「チェック済だが
    /// 外せない」状態で見せる用途）。
    pub fn add_check_item(mut self, id: usize, text: &str, checked: bool, enabled: bool) -> Self {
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
        self.push(text, None, enabled, checked, id);
        self
    }

    pub fn add_disabled_item(mut self, id: usize, text: &str) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0 | MF_GRAYED.0 | MF_DISABLED.0),
                id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.push(text, None, false, false, id);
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
        // 項目モデルも同じく親へ移す。OS が中身を埋めたサブメニュー（#797）はモデルが空なので、
        // 開くときに使う `HMENU` のほうを持っておく。
        let kind = if submenu.os_populated {
            PopupItemKind::OsSubmenu(submenu.h_menu)
        } else {
            PopupItemKind::Submenu(std::mem::take(&mut submenu.items))
        };
        self.items.push(PopupItem {
            label: text.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind,
        });
        self
    }

    /// 中身を開くときに [`with_lazy_source`](Self::with_lazy_source) の供給側から引く
    /// サブメニューを追加する（#1359）。`key` は供給側の識別子。
    ///
    /// # 標準メニューへ落ちたとき
    ///
    /// `HMENU` 側には**サブメニューでなく `fallback_id` のコマンド項目**として積む。標準の
    /// `TrackPopupMenu` で中身を後から差し込むには `WM_INITMENUPOPUP` で同期的に埋めるしか
    /// なく、遅い FS で UI スレッドが止まる（#1087）。自前ポップアップを作れなかったときだけの
    /// 経路なので、「その項目自身を選ぶ」ことだけはできる形へ倒す。モデル側と `HMENU` 側の
    /// 形がここだけ食い違うのはこのため。
    pub fn add_lazy_submenu(mut self, key: usize, text: &str, fallback_id: usize) -> Self {
        let wide_str = windows::core::HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_STRING.0),
                fallback_id,
                PCWSTR(wide_str.as_ptr()),
            );
        }
        self.items.push(PopupItem {
            label: text.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind: PopupItemKind::LazySubmenu { key },
        });
        self
    }

    pub fn add_separator(mut self) -> Self {
        unsafe {
            let _ = AppendMenuW(
                self.h_menu,
                MENU_ITEM_FLAGS(MF_SEPARATOR.0),
                0,
                PCWSTR::null(),
            );
        }
        self.items.push(PopupItem {
            label: String::new(),
            glyph: None,
            enabled: false,
            checked: false,
            kind: PopupItemKind::Separator,
        });
        self
    }

    pub fn build(self) -> HMENU {
        self.h_menu
    }

    /// ポップアップを `(x, y)`（スクリーン座標）へ出し、選ばれたコマンド id を返す（0 = 未選択）。
    ///
    /// [`with_style`](Self::with_style) が与えられていれば Windows 11 スタイルの自前ポップアップ
    /// （#853）で表示する。スタイルが無いときと、ウィンドウを作れなかったときは従来どおり
    /// `TrackPopupMenu` で表示する（見た目が OS 標準へ落ちるだけで、動作と戻り値は同じ）。
    ///
    /// # ここを直に呼ばないこと（#1725）
    ///
    /// どちらの経路も**モーダルループ**で、中で他ウィンドウのメッセージが配られる。つまり
    /// 呼び出し中は `WindowState` の排他参照を 1 つも生かしておけない。それを型で守るため、
    /// 呼んでよいのは `window_state::popup_host` だけにしてある（`tests/popup_state_borrow_test.rs`
    /// が走査して縛る）。メニューを出したいコードは
    /// [`popup_host::open`](crate::presentation::windows::window_state::popup_host::open) か
    /// [`popup_host::with_state`](crate::presentation::windows::window_state::popup_host::with_state)
    /// を使うこと。
    ///
    /// # 開く直前にカーソルを矢印へ戻す（#1741）
    ///
    /// メニューは**開く直前の形をそのまま引き継ぐ**。右ボタンドラッグのドロップメニューなら
    /// OLE が設定した「移動」カーソルのまま（OLE が元へ戻すのは `DoDragDrop` が復帰するとき＝
    /// メニューを閉じた後）、列境界で開いた列ヘッダーメニューなら列幅変更カーソルのままになる。
    ///
    /// **ポップアップのクラスカーソルでは代われない。** 自前ポップアップはマウスを自分へ
    /// `SetCapture` するため `WM_SETCURSOR` が来ず、`DefWindowProc` がクラスカーソルを引く機会が
    /// 無い（#1741 の実測: クラスカーソルだけ入れた対照では、実カーソルをメニューの上へ運んでも
    /// 列幅変更カーソルのまま）。ここで 1 回設定するのが唯一効く手当てで、指を動かさずに開いた
    /// 場合も最初のコマから矢印になる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` は有効なウィンドウであること。呼び出し中に
    /// `WindowState` の可変参照が生きていないこと（上記のとおり再入する）。
    pub(crate) unsafe fn show_popup(&self, window: HWND, x: i32, y: i32) -> usize {
        reset_cursor_to_arrow();
        if let Some(style) = self.style
            && let Some(cmd) = unsafe {
                popup_menu::track(
                    &self.items,
                    style,
                    window,
                    (x, y),
                    self.exclude,
                    self.lazy_source.as_deref(),
                )
            }
        {
            return cmd;
        }
        let flags = TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        if let Some(exclude) = self.exclude {
            // 標準メニューでも同じ約束を OS に頼む（`TPM_VERTICAL` で、縦に収まらないとき
            // 除外矩形の上へ出す）。
            let params = TPMPARAMS {
                cbSize: std::mem::size_of::<TPMPARAMS>() as u32,
                rcExclude: exclude,
            };
            let cmd = unsafe {
                TrackPopupMenuEx(
                    self.h_menu,
                    (flags | TPM_VERTICAL).0,
                    x,
                    y,
                    window,
                    Some(&params),
                )
            };
            return cmd.0 as usize;
        }
        let cmd = unsafe {
            TrackPopupMenu(
                self.h_menu,
                TRACK_POPUP_MENU_FLAGS(flags.0),
                x,
                y,
                Some(0),
                window,
                None,
            )
        };
        cmd.0 as usize
    }
}

/// メニューを開く直前にカーソルを矢印へ戻す（#1741）。
///
/// 呼ぶのは [`MenuBuilder::show_popup`] だけ——自前ポップアップと標準 `TrackPopupMenu` の
/// **両方が通る唯一の入口**なので、メニューの種類ごとに写経しないで済む。理由は
/// [`show_popup`](MenuBuilder::show_popup) のドキュメントに書いた。
fn reset_cursor_to_arrow() {
    // 取れなければ何もしない（`SetCursor(None)` はカーソルを消すので渡してはいけない）。
    if let Ok(arrow) = unsafe { LoadCursorW(None, IDC_ARROW) } {
        unsafe {
            SetCursor(Some(arrow));
        }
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

    /// 位置 `index` の項目の (種別フラグ, 状態フラグ, コマンド id) を実 `HMENU` から読む。
    ///
    /// # Safety
    ///
    /// `h_menu` は生存している `HMENU` で、`index` の項目が存在すること。
    unsafe fn read_item_at(h_menu: HMENU, index: u32) -> (u32, u32, u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemInfoW, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
        };
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID,
            ..Default::default()
        };
        // SAFETY: mii は cbSize/fMask を設定済み。h_menu と index は呼び出し側が保証する。
        unsafe { GetMenuItemInfoW(h_menu, index, true, &mut mii) }.expect("項目情報が読めること");
        (mii.fType.0, mii.fState.0, mii.wID)
    }

    #[test]
    fn the_item_model_mirrors_the_hmenu_for_every_kind_of_item() {
        // #853 で `MenuBuilder` は HMENU と項目モデルの二重帳簿になった。自前ポップアップは
        // モデルを描き、フォールバック（スタイル未指定・ウィンドウ生成失敗）は HMENU を描く。
        // 片方だけ直すと「見た目は正しいのに実行される id が違う」形で静かにずれるので、
        // **同じ builder 呼び出しから両者が同じ並び・同じ id・同じ可否になる**ことを固定する。
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetMenuItemCount, MFS_CHECKED, MFS_DISABLED, MFT_SEPARATOR,
        };

        let sub = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .add_item(11, "フルパス");
        let builder = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .add_item(1, "開く")
            .add_icon_item(2, "コピー", crate::presentation::glyph_icon::glyph::COPY)
            .add_check_item(3, "サイズ", true, true)
            .add_check_item(4, "名前", true, false)
            .add_disabled_item(5, "貼り付け")
            .add_separator()
            .add_submenu(sub, "パスのコピー");
        let h_menu = builder.h_menu;

        // SAFETY: builder が生存中なので h_menu は有効。
        let count = unsafe { GetMenuItemCount(Some(h_menu)) };
        assert_eq!(count as usize, builder.items.len(), "項目数");

        let expected_ids = [1usize, 2, 3, 4, 5, 0, 0];
        for (index, item) in builder.items.iter().enumerate() {
            // SAFETY: 上で数えた範囲内の位置を読む。
            let (ftype, fstate, id) = unsafe { read_item_at(h_menu, index as u32) };
            let is_separator = ftype & MFT_SEPARATOR.0 != 0;
            assert_eq!(
                is_separator,
                matches!(item.kind, PopupItemKind::Separator),
                "位置 {index}: 区切り線の一致"
            );
            // 区切り線は OS が問答無用で `MFS_DISABLED` を立てる（モデル側の `enabled` は
            // 「選べない」の意味で false）。可否の突き合わせは項目のほうだけで行う。
            if !is_separator {
                assert_eq!(
                    fstate & MFS_DISABLED.0 == 0,
                    item.enabled,
                    "位置 {index}: 可否の一致"
                );
                assert_eq!(
                    fstate & MFS_CHECKED.0 != 0,
                    item.checked,
                    "位置 {index}: チェックの一致"
                );
            }
            if let PopupItemKind::Command { id: model_id } = item.kind {
                assert_eq!(id as usize, model_id, "位置 {index}: コマンド id の一致");
                assert_eq!(model_id, expected_ids[index], "位置 {index}: 宣言順");
            }
        }

        // サブメニューは中身ごとモデルへ移っている（親の Drop で HMENU ごと破棄されるため、
        // ここで取り違えると自前ポップアップだけ空のサブメニューになる）。
        match &builder.items[6].kind {
            PopupItemKind::Submenu(children) => {
                assert_eq!(children.len(), 1);
                assert_eq!(children[0].label, "フルパス");
            }
            _ => panic!("サブメニューとして積まれること"),
        }

        drop(builder);
        // SAFETY: 上で作った HMENU を、以後参照しないので破棄する（サブメニューも一緒に消える）。
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    #[test]
    fn an_os_populated_submenu_keeps_its_hmenu_instead_of_a_model() {
        // シェルが `QueryContextMenu` で埋めるサブメニュー（#797）はモデルを持てない。
        // `mark_os_populated` を落とすと空のサブメニューが自前描画で出てしまうので、
        // 印が `OsSubmenu`（= `TrackPopupMenu` で開く経路）になることを固定する。
        use windows::Win32::UI::WindowsAndMessaging::DestroyMenu;

        let sub = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .mark_os_populated();
        let sub_menu = sub.h_menu;
        let builder = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .add_submenu(sub, "その他のオプション");
        let h_menu = builder.h_menu;

        match builder.items[0].kind {
            PopupItemKind::OsSubmenu(handle) => assert_eq!(handle, sub_menu),
            _ => panic!("OS が埋めたサブメニューとして積まれること"),
        }

        drop(builder);
        // SAFETY: 上で作った HMENU を、以後参照しないので破棄する。
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    /// 遅延サブメニュー（#1359）は、モデルでは遅延項目、`HMENU` では `fallback_id` のコマンド
    /// 項目として積まれること。`HMENU` 側を空のサブメニューにすると、標準メニューへ落ちた
    /// ときに中身の無い矢印項目になって何も選べない。
    #[test]
    fn a_lazy_submenu_is_lazy_in_the_model_and_a_command_in_the_hmenu() {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetMenuItemCount, GetSubMenu};

        let builder = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .add_lazy_submenu(42, "作業", 0x7501);
        let h_menu = builder.h_menu;

        match builder.items[0].kind {
            PopupItemKind::LazySubmenu { key } => assert_eq!(key, 42),
            _ => panic!("遅延サブメニューとして積まれること"),
        }

        assert_eq!(unsafe { GetMenuItemCount(Some(h_menu)) }, 1);
        // SAFETY: 1 項目あることを上で確かめた位置を読む。
        let (_, _, id) = unsafe { read_item_at(h_menu, 0) };
        assert_eq!(
            id as usize, 0x7501,
            "標準メニューでは fallback_id のコマンド"
        );
        assert!(
            unsafe { GetSubMenu(h_menu, 0) }.is_invalid(),
            "標準メニューではサブメニューにしない"
        );

        drop(builder);
        // SAFETY: 上で作った HMENU を、以後参照しないので破棄する。
        unsafe {
            let _ = DestroyMenu(h_menu);
        }
    }

    #[test]
    fn icon_items_keep_their_glyph_in_the_model_even_in_high_contrast() {
        // #1110 でアイコンを落としたのは「標準メニューは 1 色しか置けない」という制約が理由。
        // 自前ポップアップは状態ごとに色を出し分けられるので、モデルにはハイコントラストでも
        // グリフを残す（落とすと #853 の受け入れ条件「アイコンが反映される」を満たせない）。
        let builder = MenuBuilder::new_popup()
            .expect("HMENU を確保できること")
            .with_icon_style(None)
            .add_icon_item(1, "開く", crate::presentation::glyph_icon::glyph::OPEN);
        assert_eq!(
            builder.items[0].glyph,
            Some(crate::presentation::glyph_icon::glyph::OPEN)
        );
        let h_menu = builder.h_menu;
        drop(builder);
        // SAFETY: 上で作った HMENU を、以後参照しないので破棄する。
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(h_menu);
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
