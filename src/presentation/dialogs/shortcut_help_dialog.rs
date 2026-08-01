//! キーボードショートカット一覧（チートシート）ダイアログ（#906、`F1`）。
//!
//! 表示する中身は一切持たない。行の生成は
//! [`cheat_sheet::build`](crate::presentation::keyboard::cheat_sheet::build) が束縛テーブルと
//! コマンドレジストリから組み立て、ここはそれを `SysListView32` へ流し込む「器」だけを担う。
//!
//! ## 器の選び方
//!
//! 他の 19 種と同じく [`DialogHelper::register_and_create_window`] + [`dialog_wnd_proc`] の
//! 経路に載せる。こうすると `WM_CREATE` の直後に `dialog_theme::apply_to_dialog` が走り、
//! ダーク（#903）とハイコントラスト（#905）への追随が**この画面のために何も書かずに**付く
//! （`SysListView32` の暗色化・ヘッダーの `DarkMode_ItemsView` まで込み）。
//!
//! カテゴリの見出しは ListView の**グループ表示**（`LVM_ENABLEGROUPVIEW`）で出す。見出しを
//! 「キー列が空のダミー行」で代用すると、行の高さ・選択・キーボード移動が本物の行と同じに
//! なってしまい、一覧として読みにくい。ただし見出しの**描画だけ**は
//! [`DialogState::on_listview_custom_draw`] で引き取っている（テーマの色がダークで沈むため。
//! 理由はそちらの項）。
//!
//! ## リサイズ
//!
//! 一覧は 60 行を超えるので `WS_THICKFRAME` で広げられるようにし、[`layout`] 1 か所で
//! `WM_SIZE` と `WM_DPICHANGED` の両方を賄う。動作列の幅は「クライアント幅 − キー列 − 余白」で
//! 毎回引き直すので、横に広げた分がそのまま説明文へ回る。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreatePen, CreateSolidBrush, DT_CALCRECT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, FillRect, HDC, HFONT, InvalidateRect, LineTo, MoveToEx, PS_SOLID, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT, ICC_LISTVIEW_CLASSES,
    INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCDI_GROUP, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW,
    LVGA_HEADER_LEFT, LVGF_ALIGN, LVGF_GROUPID, LVGF_HEADER, LVGGR_HEADER, LVGROUP, LVIF_GROUPID,
    LVIF_TEXT, LVITEMW, LVM_ENABLEGROUPVIEW, LVM_GETGROUPRECT, LVM_INSERTCOLUMNW, LVM_INSERTGROUP,
    LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMTEXTW,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_NOSORTHEADER, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, NM_CUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgItem, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETMINMAXINFO, WM_NOTIFY, WM_SIZE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{PWSTR, w};

use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::dialog_theme;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::keyboard::cheat_sheet::{self, ShortcutCategory};

// コントロール ID
const ID_LISTVIEW: i32 = 101;
const ID_HINT: i32 = 102;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

const ALL_CONTROL_IDS: [i32; 3] = [ID_LISTVIEW, ID_HINT, ID_BTN_CLOSE];

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 660;
const DIALOG_CLIENT_HEIGHT: i32 = 560;
/// 広げる方向は自由だが、これより小さくすると一覧が読めなくなる。
const MIN_CLIENT_WIDTH: i32 = 480;
const MIN_CLIENT_HEIGHT: i32 = 320;
const MARGIN: i32 = 12;
const HINT_HEIGHT: i32 = 18;
/// ヒント行と一覧・区切り線の間。
const HINT_GAP: i32 = 8;
const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
/// 区切り線とボタンの上下パディング。
const BUTTON_BAND_PAD: i32 = 12;
/// キー列の幅。最長は `Ctrl+Shift+A 〜 Ctrl+Shift+Z`。
const KEYS_COLUMN_WIDTH: i32 = 210;
/// 動作列の幅を出すときに縦スクロールバーぶん差し引く量。
const SCROLLBAR_ALLOWANCE: i32 = 24;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// UTF-16 の NUL 終端バッファ。`LVITEMW` / `LVGROUP` へ渡すあいだ生存させる必要がある。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct DialogState {
    /// 表示する内容。`on_create` で 1 度だけ組み立てる。
    sheet: Vec<ShortcutCategory>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    /// 現在のクライアント高さ（px）。`button_area_top` が区切り線の位置を出すのに使う。
    client_height: i32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        // 一覧本体。読むだけの表なので、列ヘッダーのクリックソート（`LVS_NOSORTHEADER`）は
        // 無効にする——カテゴリのグループ表示と並び替えは両立せず、押せるのに何も起きない
        // ヘッダーになるため。
        let lv_style = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_TABSTOP.0
                | WS_BORDER.0
                | LVS_REPORT
                | LVS_SINGLESEL
                | LVS_SHOWSELALWAYS
                | LVS_NOSORTHEADER,
        );
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(MARGIN, MARGIN, 100, 100) // 実寸は layout() が入れる
            .id(ID_LISTVIEW)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("shortcut-help-hint"))
            .rect(MARGIN, MARGIN, 100, HINT_HEIGHT)
            .id(ID_HINT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP)
            .rect(MARGIN, MARGIN, BUTTON_WIDTH, BUTTON_HEIGHT)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// 列・グループ・行を一覧へ流し込む。内容は生成時に確定するので 1 度きり。
    fn populate(&self, window: HWND) {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return;
        };
        unsafe {
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                )),
            );
        }

        for (index, title) in [
            (0usize, crate::fl!("shortcut-help-column-keys")),
            (1, crate::fl!("shortcut-help-column-action")),
        ] {
            let mut text = wide(&title);
            let mut col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: s(KEYS_COLUMN_WIDTH, self.dpi),
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    lv,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut col as *mut _ as isize)),
                );
            }
        }

        // グループ表示を有効にしてからグループと行を積む。
        unsafe {
            SendMessageW(lv, LVM_ENABLEGROUPVIEW, Some(WPARAM(1)), Some(LPARAM(0)));
        }

        let mut row = 0i32;
        for (group_id, category) in self.sheet.iter().enumerate() {
            let mut header = wide(&category.title);
            let mut group = LVGROUP {
                cbSize: std::mem::size_of::<LVGROUP>() as u32,
                mask: LVGF_HEADER | LVGF_GROUPID | LVGF_ALIGN,
                pszHeader: PWSTR(header.as_mut_ptr()),
                iGroupId: group_id as i32,
                uAlign: LVGA_HEADER_LEFT,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    lv,
                    LVM_INSERTGROUP,
                    Some(WPARAM(usize::MAX)), // 末尾へ追加
                    Some(LPARAM(&mut group as *mut _ as isize)),
                );
            }

            for entry in &category.entries {
                let mut keys = wide(&entry.keys);
                let mut item = LVITEMW {
                    mask: LVIF_TEXT | LVIF_GROUPID,
                    iItem: row,
                    iSubItem: 0,
                    pszText: PWSTR(keys.as_mut_ptr()),
                    cchTextMax: keys.len() as i32,
                    iGroupId: group_id as i32,
                    ..Default::default()
                };
                let inserted = unsafe {
                    SendMessageW(
                        lv,
                        LVM_INSERTITEMW,
                        None,
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    )
                };
                if inserted.0 < 0 {
                    continue;
                }
                let mut action = wide(&entry.description_with_note());
                let mut sub = LVITEMW {
                    mask: LVIF_TEXT,
                    iSubItem: 1,
                    pszText: PWSTR(action.as_mut_ptr()),
                    cchTextMax: action.len() as i32,
                    ..Default::default()
                };
                unsafe {
                    SendMessageW(
                        lv,
                        LVM_SETITEMTEXTW,
                        Some(WPARAM(inserted.0 as usize)),
                        Some(LPARAM(&mut sub as *mut _ as isize)),
                    );
                }
                row += 1;
            }
        }
    }

    /// 区切り線の y（クライアント座標）。ボタン帯の上辺。
    fn separator_y(&self) -> i32 {
        self.client_height - s(BUTTON_BAND_PAD * 2 + BUTTON_HEIGHT, self.dpi)
    }

    /// 現在のクライアントサイズに合わせて子を敷き直す。`WM_SIZE` と `WM_DPICHANGED` の共通経路。
    fn layout(&self, window: HWND) {
        let dpi = self.dpi;
        let mut client = RECT::default();
        if unsafe { GetClientRect(window, &mut client) }.is_err() {
            return;
        }
        let width = client.right - client.left;
        let margin = s(MARGIN, dpi);
        let content_width = (width - margin * 2).max(0);

        let separator_y = self.separator_y();
        let hint_y = separator_y - s(HINT_GAP, dpi) - s(HINT_HEIGHT, dpi);
        let list_height = (hint_y - s(HINT_GAP, dpi) - margin).max(0);

        let place = |ctrl_id: i32, x: i32, y: i32, w: i32, h: i32| {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
                unsafe {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
        };
        place(ID_LISTVIEW, margin, margin, content_width, list_height);
        place(ID_HINT, margin, hint_y, content_width, s(HINT_HEIGHT, dpi));
        place(
            ID_BTN_CLOSE,
            width - margin - s(BUTTON_WIDTH, dpi),
            separator_y + s(BUTTON_BAND_PAD, dpi),
            s(BUTTON_WIDTH, dpi),
            s(BUTTON_HEIGHT, dpi),
        );

        // 動作列は残り幅いっぱい。キー列は固定なので、広げた分がそのまま説明文へ回る。
        if let Ok(lv) = unsafe { GetDlgItem(Some(window), ID_LISTVIEW) } {
            let action_width =
                (content_width - s(KEYS_COLUMN_WIDTH, dpi) - s(SCROLLBAR_ALLOWANCE, dpi)).max(0);
            unsafe {
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(0)),
                    Some(LPARAM(s(KEYS_COLUMN_WIDTH, dpi) as isize)),
                );
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(1)),
                    Some(LPARAM(action_width as isize)),
                );
            }
        }
    }
}

/// グループ見出しの左インデント（96 DPI 基準）。OS 既定の見え方に寄せた実測値。
const GROUP_HEADER_INDENT: i32 = 4;
/// 見出しの文字と、その右へ伸びる区切り線とのすき間。
const GROUP_HEADER_RULE_GAP: i32 = 8;

impl DialogState {
    /// グループ見出しを自前で描く（#906）。
    ///
    /// **`clrText` の差し替えでは色が変わらない。** 行（`LVCDI_ITEM`）と違い、見出しの色は
    /// テーマの `LVP_GROUPHEADER` から取られ、`NMLVCUSTOMDRAW::clrText` は無視される
    /// （実測: `CDRF_NEWFONT` で色を渡しても `#272D79` のまま）。`LVM_SETTEXTCOLOR` も行にしか
    /// 効かない。ダークでは暗い地（`#282828`）にこの濃い青がほとんど沈むため、`CDRF_SKIPDEFAULT`
    /// で描画ごと引き取る。
    ///
    /// **3 テーマとも自前で描く。** ダークだけ差し替えると 2 通りの見え方を抱えることになるし、
    /// 見出しは本 Issue で新設した要素なので「ライトは現状維持」（#903）で守るべき既存の姿が
    /// そもそも無い。色はすべて [`DialogPalette`](dialog_theme::DialogPalette) から取るので、
    /// ハイコントラストではシステム色がそのまま入る。
    ///
    /// `dialog_theme` 側でテーマクラスを替える手もあるが、あのモジュールは接続管理・同期
    /// プレビュー・一括リネームの一覧も見ているので、この 1 画面のためにグローバルな見た目は
    /// 動かさない。
    fn on_listview_custom_draw(&self, window: HWND, lparam: LPARAM) -> LRESULT {
        let nmcd = lparam.0 as *mut NMLVCUSTOMDRAW;
        if nmcd.is_null() {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        let (stage, item_type) = unsafe { ((*nmcd).nmcd.dwDrawStage, (*nmcd).dwItemType) };
        if stage != CDDS_PREPAINT {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        // **グループは `CDDS_ITEMPREPAINT` では来ない。** 行の描画と違い、見出しは
        // `CDDS_PREPAINT` に `dwItemType = LVCDI_GROUP` を載せて 1 通ずつ届く（実測: 一覧本体の
        // prepaint が `LVCDI_ITEMSLIST`、続いてグループごとに `LVCDI_GROUP`、行は
        // `CDDS_ITEMPREPAINT` + `LVCDI_ITEM`）。`CDDS_ITEMPREPAINT` で待ち受けても永久に来ない。
        if item_type != LVCDI_GROUP {
            // 一覧本体の prepaint。ここで打ち切らず、以降の通知を受け取り続ける。
            return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
        }
        let (hdc, group_id) = unsafe { ((*nmcd).nmcd.hdc, (*nmcd).nmcd.dwItemSpec) };
        let Some(title) = self.sheet.get(group_id).map(|c| c.title.as_str()) else {
            return LRESULT(CDRF_DODEFAULT as isize);
        };
        // **`nmcd.rc` は見出しではなくグループ全体の矩形**（実測: 見出し + 配下の全行で高さ
        // 524px）。そのまま塗ると配下の行の地まで潰し、文字は群の中央＝行の裏に描かれて見えない。
        // 見出しだけの矩形は `LVM_GETGROUPRECT` に `LVGGR_HEADER` で問い合わせる。
        let Some(header_rect) = self.group_header_rect(window, group_id) else {
            return LRESULT(CDRF_DODEFAULT as isize);
        };
        self.draw_group_header(window, hdc, header_rect, title);
        LRESULT(CDRF_SKIPDEFAULT as isize)
    }

    /// グループ `group_id` の**見出し行だけ**の矩形（一覧のクライアント座標）。
    fn group_header_rect(&self, window: HWND, group_id: usize) -> Option<RECT> {
        let lv = unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }.ok()?;
        // 入力として `top` に LVGGR_* を入れて渡す（この API 固有の作法）。
        let mut rect = RECT {
            top: LVGGR_HEADER as i32,
            ..Default::default()
        };
        let ok = unsafe {
            SendMessageW(
                lv,
                LVM_GETGROUPRECT,
                Some(WPARAM(group_id)),
                Some(LPARAM(&mut rect as *mut _ as isize)),
            )
        };
        (ok.0 != 0).then_some(rect)
    }

    /// 見出し 1 本ぶんの描画。文字を左に置き、その右へ区切り線を引く（OS 既定と同じ形）。
    fn draw_group_header(&self, window: HWND, hdc: HDC, rect: RECT, title: &str) {
        let palette = dialog_theme::palette_for(window);
        let mut text: Vec<u16> = title.encode_utf16().collect();
        unsafe {
            // 地は一覧の面と同じ。`CDRF_SKIPDEFAULT` は既定描画ごと止めるので自分で塗る。
            let brush = CreateSolidBrush(palette.field_bg);
            let _ = FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());

            let old_font = SelectObject(hdc, self.h_font.into());
            let _ = SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, palette.emphasis);

            let mut text_rect = RECT {
                left: rect.left + s(GROUP_HEADER_INDENT, self.dpi),
                ..rect
            };
            DrawTextW(
                hdc,
                &mut text,
                &mut text_rect,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CALCRECT,
            );
            let text_right = text_rect.right.min(rect.right);
            let mut draw_rect = RECT {
                left: rect.left + s(GROUP_HEADER_INDENT, self.dpi),
                right: text_right,
                ..rect
            };
            DrawTextW(
                hdc,
                &mut text,
                &mut draw_rect,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );

            let rule_left = text_right + s(GROUP_HEADER_RULE_GAP, self.dpi);
            if rule_left < rect.right {
                let y = (rect.top + rect.bottom) / 2;
                let pen = CreatePen(PS_SOLID, 1, palette.separator);
                let old_pen = SelectObject(hdc, pen.into());
                let _ = MoveToEx(hdc, rule_left, y, None);
                let _ = LineTo(hdc, rect.right, y);
                SelectObject(hdc, old_pen);
                let _ = DeleteObject(pen.into());
            }
            SelectObject(hdc, old_font);
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.populate(window);
        let mut client = RECT::default();
        if unsafe { GetClientRect(window, &mut client) }.is_ok() {
            self.client_height = client.bottom - client.top;
        }
        self.layout(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        // `Esc` は `IsDialogMessageW` が `IDCANCEL`（= `ID_CANCEL`）として届ける。
        if id == id::ID_CANCEL {
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(self.separator_y())
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            // カテゴリ見出しの描画（3 テーマとも自前。理由は `on_listview_custom_draw`）。
            WM_NOTIFY => {
                let hdr = lparam.0 as *const NMHDR;
                if hdr.is_null() {
                    return None;
                }
                let (id, code) = unsafe { ((*hdr).idFrom, (*hdr).code) };
                (id == ID_LISTVIEW as usize && code == NM_CUSTOMDRAW)
                    .then(|| self.on_listview_custom_draw(window, lparam))
            }
            WM_SIZE => {
                self.client_height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                self.layout(window);
                // 区切り線とボタン帯は WM_PAINT で描くので、縮めたときに古い線が残らないよう
                // 明示的に無効化する。
                unsafe {
                    let _ = InvalidateRect(Some(window), None, true);
                }
                Some(LRESULT(0))
            }
            // 一覧が読めなくなる大きさまで縮められないようにする。
            WM_GETMINMAXINFO => {
                let info = lparam.0 as *mut MINMAXINFO;
                if info.is_null() {
                    return None;
                }
                let (w, h) = DialogHelper::calculate_window_size(
                    s(MIN_CLIENT_WIDTH, self.dpi),
                    s(MIN_CLIENT_HEIGHT, self.dpi),
                    dialog_style(),
                    WINDOW_EX_STYLE::default(),
                    self.dpi,
                );
                unsafe {
                    (*info).ptMinTrackSize.x = w;
                    (*info).ptMinTrackSize.y = h;
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            // 見出しの自前描画も同じフォントを選ぶので、ここを更新しないと見出しだけ旧 DPI の
            // 字面のまま取り残される（`WM_SETFONT` を配った子とちぐはぐになる）。
            self.h_font = new_font;
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        // 推奨矩形の適用で WM_SIZE が来るが、来ない実装差に備えて自分でも高さを取り直す。
        let mut client = RECT::default();
        if unsafe { GetClientRect(window, &mut client) }.is_ok() {
            self.client_height = client.bottom - client.top;
        }
        self.layout(window);
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

/// ウィンドウスタイル。`WM_GETMINMAXINFO` の枠込みサイズ換算と生成で同じ値を使う。
fn dialog_style() -> WINDOW_STYLE {
    WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_THICKFRAME
}

pub struct ShortcutHelpDialog {
    parent: HWND,
}

impl ShortcutHelpDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// ショートカット一覧を開く（#906）。閉じるまで戻らない（モーダル）。
    pub fn show(&self, h_font: HFONT) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            sheet: cheat_sheet::build(),
            h_font,
            owned_font: None,
            dpi,
            client_height: s(DIALOG_CLIENT_HEIGHT, dpi),
        }));
        let state_ptr = Rc::into_raw(state);

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerShortcutHelpDialog"),
            title: &crate::fl!("shortcut-help-title"),
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: dialog_style(),
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        // モーダルなので `WM_DESTROY` では解放されない（所有権はここ）。
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}
