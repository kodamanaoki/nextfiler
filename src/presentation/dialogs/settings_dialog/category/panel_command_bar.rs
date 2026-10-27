//! 「カスタマイズ > コマンドバー」パネル（#2605）。`[command_bar]`（#2604）の並びを編集する。
//!
//! 左の一覧（検索つき）が追加できるコマンド、右の一覧が今の並びで、帯のボタン → 境界行 →
//! 「…」の中身を 1 本で見せる。どちらもアイコン（帯で描くのと同じグリフ）と名前を並べるので、
//! 右の一覧がそのままプレビューになる。境界をまたぐ移動（帯の末尾で「下へ」→「…」の先頭）は
//! 編集モデル [`CommandBarDraft`] が持つ。
//!
//! **何も変えていなければ書き戻さない**——手書きの `[command_bar]`（不明名・表記ゆれ）を
//! 正規化して壊さないため。変えたときは正規名で両方の列を書き直し、既定と同じならセクションごと
//! 消す。保存した並びは再起動せずに効く（`SettingsChanged` → `binding::command_bar()`）。
//!
//! ユーザー定義コマンドの候補は、キーバインドのパネルと同じく**ダイアログを開いた時点の登録**から
//! 作る（同じダイアログで付け足したエイリアスは開き直すまで出ない）。

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    HIMAGELIST, ICC_LISTVIEW_CLASSES, ILC_COLOR32, ILC_MASK, INITCOMMONCONTROLSEX,
    ImageList_Create, ImageList_Destroy, ImageList_ReplaceIcon, InitCommonControlsEx,
    LIST_VIEW_ITEM_STATE_FLAGS, LVCF_WIDTH, LVCOLUMNW, LVIF_IMAGE, LVIF_TEXT, LVIS_FOCUSED,
    LVIS_SELECTED, LVITEMW, LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETIMAGELIST, LVM_SETITEMSTATE, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_NOCOLUMNHEADER, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, LVSIL_SMALL, WC_LISTVIEWW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PWSTR, w};

use crate::domain::config::AppConfig as Config;
use crate::presentation::command_registry;
use crate::presentation::components::toolbar::commands::draft::{
    Column, CommandBarDraft, DraftItem, Row,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::dialog_theme;
use crate::presentation::glyph_icon::{self, glyph};

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はダイアログ全体で一意にする（#855）。3700 番台までが使用中。
pub const ID_CB_FILTER_LABEL: i32 = 3900;
pub const ID_CB_FILTER: i32 = 3901;
pub const ID_CB_CANDIDATES: i32 = 3902;
pub const ID_CB_BTN_ADD_PRIMARY: i32 = 3903;
pub const ID_CB_BTN_ADD_OVERFLOW: i32 = 3904;
pub const ID_CB_LAYOUT_LABEL: i32 = 3905;
pub const ID_CB_LAYOUT: i32 = 3906;
pub const ID_CB_BTN_UP: i32 = 3907;
pub const ID_CB_BTN_DOWN: i32 = 3908;
pub const ID_CB_BTN_REMOVE: i32 = 3909;
pub const ID_CB_BTN_SEPARATOR: i32 = 3910;
pub const ID_CB_BTN_RESET: i32 = 3911;
pub const ID_CB_NOTE: i32 = 3912;

const EN_CHANGE: u32 = 0x0300;
const BN_CLICKED: u32 = 0;
/// 行にアイコンを置かない（区切り線・境界）。`LVITEMW::iImage` の特別値。
const I_IMAGENONE: i32 = -2;

/// (id, x, y, w, h) の 96 DPI 基準レイアウト。パネル領域は 520×446（`settings_dialog/layout.rs`）。
const LAYOUT: &[(i32, i32, i32, i32, i32)] = &[
    (ID_CB_FILTER_LABEL, 16, 13, 60, 18),
    (ID_CB_FILTER, 80, 10, 136, 24),
    (ID_CB_CANDIDATES, 16, 42, 200, 292),
    (ID_CB_BTN_ADD_PRIMARY, 16, 340, 200, 28),
    (ID_CB_BTN_ADD_OVERFLOW, 16, 374, 200, 28),
    (ID_CB_LAYOUT_LABEL, 232, 13, 272, 18),
    (ID_CB_LAYOUT, 232, 42, 272, 292),
    (ID_CB_BTN_UP, 232, 340, 132, 28),
    (ID_CB_BTN_DOWN, 372, 340, 132, 28),
    (ID_CB_BTN_REMOVE, 232, 374, 132, 28),
    (ID_CB_BTN_SEPARATOR, 372, 374, 132, 28),
    (ID_CB_BTN_RESET, 16, 412, 160, 28),
    (ID_CB_NOTE, 184, 410, 320, 32),
];

/// 一覧の列幅を一覧の幅から引く分（縦スクロールバーと枠）。96 DPI 基準。
const COLUMN_MARGIN: i32 = 24;

/// 行のアイコンの大きさ（96 DPI 基準）。
const ICON_PX: i32 = 16;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn layout_of(ctrl_id: i32) -> (i32, i32, i32, i32) {
    let &(_, x, y, width, height) = LAYOUT.iter().find(|(id, ..)| *id == ctrl_id).unwrap();
    (x, y, width, height)
}

/// イメージリストに載せるグリフの並び（index がそのまま `iImage`）。配線済みの内蔵コマンドの
/// glyph と、ユーザー定義コマンド（ターミナル）・glyph の無いコマンド（稲妻）。
fn glyph_table() -> Vec<u16> {
    let mut table = vec![glyph::LIGHTNING_BOLT, glyph::TERMINAL];
    for c in command_registry::COMMANDS.iter().filter(|c| c.in_palette) {
        if let Some(g) = c.glyph
            && !table.contains(&g)
        {
            table.push(g);
        }
    }
    table
}

/// `glyphs` を `dpi` の大きさ・`color` 色で描いたイメージリスト。描けなかったグリフは稲妻で
/// 穴を埋める——詰めると以降の index がずれて別の絵が出るため。
fn build_image_list(glyphs: &[u16], dpi: u32, color: COLORREF) -> HIMAGELIST {
    let size = s(ICON_PX, dpi);
    let list =
        unsafe { ImageList_Create(size, size, ILC_COLOR32 | ILC_MASK, glyphs.len() as i32, 4) };
    if list.0 == 0 {
        return list;
    }
    let fallback = glyph_icon::render_hicon(glyph::LIGHTNING_BOLT, size, color);
    for &g in glyphs {
        let icon = glyph_icon::render_hicon(g, size, color);
        unsafe {
            match icon {
                Some(icon) => {
                    ImageList_ReplaceIcon(list, -1, icon);
                    let _ = DestroyIcon(icon);
                }
                None => {
                    if let Some(f) = fallback {
                        ImageList_ReplaceIcon(list, -1, f);
                    }
                }
            }
        }
    }
    if let Some(f) = fallback {
        unsafe {
            let _ = DestroyIcon(f);
        }
    }
    list
}

/// コマンドバーカテゴリのパネル。
pub struct CommandBarPanel {
    container: HWND,
    filter: HWND,
    candidates: HWND,
    layout: HWND,
    draft: RefCell<CommandBarDraft>,
    glyphs: Vec<u16>,
    icon_color: COLORREF,
    /// いま左の一覧に出ている候補（行の並び順）。
    shown_candidates: RefCell<Vec<DraftItem>>,
    /// いま右の一覧に出ている行（行の並び順）。
    shown_rows: RefCell<Vec<Row>>,
    /// 一覧の組み直し中。組み直しが起こす `LVN_ITEMCHANGED` をまとめて最後に 1 回だけ扱う。
    repopulating: Cell<bool>,
}

/// コマンドバーパネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    unsafe {
        let icce = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        };
        let _ = InitCommonControlsEx(&icce);
    }

    let list_style = WINDOW_STYLE(
        WS_CHILD.0
            | WS_VISIBLE.0
            | WS_BORDER.0
            | LVS_REPORT
            | LVS_NOCOLUMNHEADER
            | LVS_SHOWSELALWAYS
            | LVS_SINGLESEL,
    );
    let mut handles = Vec::with_capacity(LAYOUT.len());
    for &(ctrl_id, x, y, width, height) in LAYOUT {
        let text = match ctrl_id {
            ID_CB_FILTER_LABEL => crate::fl!("settings-command-bar-filter"),
            ID_CB_BTN_ADD_PRIMARY => crate::fl!("settings-command-bar-btn-add-primary"),
            ID_CB_BTN_ADD_OVERFLOW => crate::fl!("settings-command-bar-btn-add-overflow"),
            ID_CB_LAYOUT_LABEL => crate::fl!("settings-command-bar-layout"),
            ID_CB_BTN_UP => crate::fl!("settings-command-bar-btn-up"),
            ID_CB_BTN_DOWN => crate::fl!("settings-command-bar-btn-down"),
            ID_CB_BTN_REMOVE => crate::fl!("settings-command-bar-btn-remove"),
            ID_CB_BTN_SEPARATOR => crate::fl!("settings-command-bar-btn-separator"),
            ID_CB_BTN_RESET => crate::fl!("settings-command-bar-btn-reset"),
            ID_CB_NOTE => crate::fl!("settings-command-bar-note"),
            _ => String::new(),
        };
        let builder = ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(x, y, width, height)
            .id(ctrl_id);
        let builder = match ctrl_id {
            ID_CB_FILTER => builder
                .class(w!("EDIT"))
                .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32)),
            ID_CB_CANDIDATES | ID_CB_LAYOUT => builder.class(WC_LISTVIEWW).style(list_style),
            ID_CB_BTN_ADD_PRIMARY | ID_CB_BTN_UP | ID_CB_BTN_RESET => builder.class(w!("BUTTON")),
            // ボタンの並びは矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            ID_CB_BTN_ADD_OVERFLOW | ID_CB_BTN_DOWN | ID_CB_BTN_REMOVE | ID_CB_BTN_SEPARATOR => {
                builder
                    .class(w!("BUTTON"))
                    .group_member(GroupMember::Button)
            }
            _ => builder,
        };
        handles.push(builder.build()?);
    }
    let item = |ctrl_id: i32| {
        let index = LAYOUT.iter().position(|(id, ..)| *id == ctrl_id).unwrap();
        handles[index]
    };

    let glyphs = glyph_table();
    let icon_color = dialog_theme::palette_for(parent).field_text;
    for ctrl_id in [ID_CB_CANDIDATES, ID_CB_LAYOUT] {
        let list = item(ctrl_id);
        let (_, _, width, _) = layout_of(ctrl_id);
        unsafe {
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                )),
            );
            let mut col = LVCOLUMNW {
                mask: LVCF_WIDTH,
                cx: s(width - COLUMN_MARGIN, dpi),
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );
        }
        set_image_list(list, build_image_list(&glyphs, dpi, icon_color));
    }

    let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
    DialogHelper::apply_font_to_controls(parent, &all_ids, h_font);

    let panel = CommandBarPanel {
        container: parent,
        filter: item(ID_CB_FILTER),
        candidates: item(ID_CB_CANDIDATES),
        layout: item(ID_CB_LAYOUT),
        draft: RefCell::new(CommandBarDraft::from_config(config)),
        glyphs,
        icon_color,
        shown_candidates: RefCell::new(Vec::new()),
        shown_rows: RefCell::new(Vec::new()),
        repopulating: Cell::new(false),
    };
    panel.populate_candidates(None);
    panel.populate_layout(None);
    Ok(Box::new(panel))
}

/// 一覧へイメージリストを差し込み、差し替えた古いほうを破棄する（一覧は自分が持つリストを
/// 破棄時に壊すので、`LVS_SHAREIMAGELISTS` は付けない）。
fn set_image_list(list: HWND, images: HIMAGELIST) {
    let old = unsafe {
        SendMessageW(
            list,
            LVM_SETIMAGELIST,
            Some(WPARAM(LVSIL_SMALL as usize)),
            Some(LPARAM(images.0)),
        )
    };
    if old.0 != 0 {
        unsafe {
            let _ = ImageList_Destroy(Some(HIMAGELIST(old.0)));
        }
    }
}

fn selected_index(list: HWND) -> Option<usize> {
    let index = unsafe {
        SendMessageW(
            list,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
        .0
    };
    usize::try_from(index).ok()
}

fn select_index(list: HWND, row: usize) {
    let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
    let mut item = LVITEMW {
        stateMask: flags,
        state: flags,
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            list,
            LVM_SETITEMSTATE,
            Some(WPARAM(row)),
            Some(LPARAM(&mut item as *mut _ as isize)),
        );
        SendMessageW(list, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
    }
}

/// 一覧を `(テキスト, アイコンの index)` の並びで作り直す。
fn fill(list: HWND, rows: &[(String, i32)]) {
    unsafe {
        SendMessageW(list, LVM_DELETEALLITEMS, None, None);
        for (index, (text, image)) in rows.iter().enumerate() {
            let mut text = wide(text);
            let mut item = LVITEMW {
                mask: LVIF_TEXT | LVIF_IMAGE,
                iItem: index as i32,
                pszText: PWSTR(text.as_mut_ptr()),
                iImage: *image,
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }
}

impl CommandBarPanel {
    fn filter_text(&self) -> String {
        let length = unsafe { GetWindowTextLengthW(self.filter) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let written = unsafe { GetWindowTextW(self.filter, &mut buffer) };
        String::from_utf16_lossy(&buffer[..written.max(0) as usize])
    }

    fn image_of(&self, item: &DraftItem) -> i32 {
        item.glyph()
            .and_then(|g| self.glyphs.iter().position(|x| *x == g))
            .map_or(I_IMAGENONE, |i| i as i32)
    }

    fn row_text(row: &Row) -> String {
        match row {
            Row::Boundary => crate::fl!("settings-command-bar-boundary-row"),
            Row::Item {
                item: DraftItem::Separator,
                ..
            } => crate::fl!("settings-command-bar-separator-row"),
            Row::Item { item, .. } => item.label(),
        }
    }

    /// 左の一覧（候補）を組み直す。`keep` は選び直す行（範囲外は末尾へ寄せる）。
    fn populate_candidates(&self, keep: Option<usize>) {
        let candidates = self.draft.borrow().candidates(&self.filter_text());
        let rows: Vec<(String, i32)> = candidates
            .iter()
            .map(|c| (c.label.clone(), self.image_of(&c.item)))
            .collect();
        *self.shown_candidates.borrow_mut() = candidates.into_iter().map(|c| c.item).collect();

        self.repopulating.set(true);
        fill(self.candidates, &rows);
        if let Some(i) = keep
            && !rows.is_empty()
        {
            select_index(self.candidates, i.min(rows.len() - 1));
        }
        self.repopulating.set(false);
        self.update_buttons();
    }

    /// 右の一覧（並び）を組み直す。`keep` は選び直す位置。
    fn populate_layout(&self, keep: Option<(Column, usize)>) {
        let rows = self.draft.borrow().rows();
        let texts: Vec<(String, i32)> = rows
            .iter()
            .map(|r| {
                let image = match r {
                    Row::Item { item, .. } => self.image_of(item),
                    Row::Boundary => I_IMAGENONE,
                };
                (Self::row_text(r), image)
            })
            .collect();
        *self.shown_rows.borrow_mut() = rows.clone();

        self.repopulating.set(true);
        fill(self.layout, &texts);
        if let Some((column, index)) = keep
            && let Some(pos) = rows.iter().position(|r| {
                matches!(r, Row::Item { column: c, index: i, .. } if *c == column && *i == index)
            })
        {
            select_index(self.layout, pos);
        }
        self.repopulating.set(false);
        self.update_buttons();
    }

    /// 並びを変えたあとに両方の一覧を組み直す（配置済みかどうかで候補も変わる）。左の選択は
    /// 同じ位置に残す——足した直後なら次の候補になり、続けて足せる。
    fn populate(&self, keep_row: Option<(Column, usize)>) {
        self.populate_candidates(selected_index(self.candidates));
        self.populate_layout(keep_row);
    }

    fn selected_candidate(&self) -> Option<(usize, DraftItem)> {
        let index = selected_index(self.candidates)?;
        let item = self.shown_candidates.borrow().get(index).cloned()?;
        Some((index, item))
    }

    fn selected_row(&self) -> Option<Row> {
        let index = selected_index(self.layout)?;
        self.shown_rows.borrow().get(index).cloned()
    }

    /// `column` へ足すときの挿入位置。選んだ行が同じ列にあればその直後、境界を選んでいて
    /// 「…」へ足すなら「…」の先頭（境界の直下）、それ以外は列の末尾（`None`）。
    fn insertion_point(&self, column: Column) -> Option<usize> {
        match self.selected_row() {
            Some(Row::Item {
                column: c, index, ..
            }) if c == column => Some(index + 1),
            Some(Row::Boundary) if column == Column::Overflow => Some(0),
            _ => None,
        }
    }

    /// 区切り線を足す位置（選んだ行の直後）。整えると消える位置なら `None`。
    fn separator_point(&self) -> Option<(Column, usize)> {
        let Some(Row::Item { column, index, .. }) = self.selected_row() else {
            return None;
        };
        self.draft
            .borrow()
            .can_insert_separator(column, index + 1)
            .then_some((column, index + 1))
    }

    fn update_buttons(&self) {
        let has_candidate = self.selected_candidate().is_some();
        let row = self.selected_row();
        let overflow_len = self.draft.borrow().overflow().len();
        let (can_up, can_down, can_remove) = match &row {
            Some(Row::Item { column, index, .. }) => (
                !(*column == Column::Primary && *index == 0),
                !(*column == Column::Overflow && index + 1 == overflow_len),
                true,
            ),
            _ => (false, false, false),
        };
        for (ctrl_id, enabled) in [
            (ID_CB_BTN_ADD_PRIMARY, has_candidate),
            (ID_CB_BTN_ADD_OVERFLOW, has_candidate),
            (ID_CB_BTN_UP, can_up),
            (ID_CB_BTN_DOWN, can_down),
            (ID_CB_BTN_REMOVE, can_remove),
            (ID_CB_BTN_SEPARATOR, self.separator_point().is_some()),
        ] {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = EnableWindow(ctrl, enabled);
                }
            }
        }
    }

    fn handle_add(&self, column: Column) {
        let Some((_, item)) = self.selected_candidate() else {
            return;
        };
        let at = self.insertion_point(column);
        let added = self.draft.borrow_mut().add(column, at, item);
        self.populate(added.map(|at| (column, at)));
    }

    fn handle_separator(&self) {
        let Some((column, at)) = self.separator_point() else {
            return;
        };
        let added = self.draft.borrow_mut().insert_separator(column, at);
        self.populate(added.map(|at| (column, at)));
    }

    fn handle_remove(&self) {
        let Some(Row::Item { column, index, .. }) = self.selected_row() else {
            return;
        };
        self.draft.borrow_mut().remove(column, index);
        let len = match column {
            Column::Primary => self.draft.borrow().primary().len(),
            Column::Overflow => self.draft.borrow().overflow().len(),
        };
        let keep = (len > 0).then(|| (column, index.min(len - 1)));
        self.populate(keep);
    }

    fn handle_move(&self, up: bool) {
        let Some(Row::Item { column, index, .. }) = self.selected_row() else {
            return;
        };
        let moved = if up {
            self.draft.borrow_mut().move_up(column, index)
        } else {
            self.draft.borrow_mut().move_down(column, index)
        };
        if let Some(to) = moved {
            self.populate(Some(to));
        }
    }

    fn handle_reset(&self) {
        self.draft.borrow_mut().reset_to_default();
        self.populate(None);
    }
}

impl SettingsPanel for CommandBarPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let draft = self.draft.borrow();
        // 無変更なら手書きの `[command_bar]` に触れない（モジュール冒頭）。
        if draft.is_dirty() {
            config.command_bar = draft.to_config();
        }
    }

    fn reposition(&self, dpi: u32) {
        for &(ctrl_id, x, y, width, height) in LAYOUT {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(width, dpi),
                        s(height, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        for (list, ctrl_id) in [
            (self.candidates, ID_CB_CANDIDATES),
            (self.layout, ID_CB_LAYOUT),
        ] {
            let (_, _, width, _) = layout_of(ctrl_id);
            unsafe {
                SendMessageW(
                    list,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(0)),
                    Some(LPARAM(s(width - COLUMN_MARGIN, dpi) as isize)),
                );
            }
            // アイコンの大きさも DPI に合わせて焼き直す。
            set_image_list(list, build_image_list(&self.glyphs, dpi, self.icon_color));
        }
    }

    fn apply_font(&self, font: HFONT) {
        let all_ids: Vec<i32> = LAYOUT.iter().map(|(id, ..)| *id).collect();
        DialogHelper::apply_font_to_controls(self.container, &all_ids, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, _window: HWND, id: i32, code: u32) -> bool {
        match id {
            ID_CB_FILTER => {
                // 検索は候補だけを組み直す。並びまで組み直すと右の選択が消え、「選んだ行の直後へ
                // 追加」の基準を失う。
                if code == EN_CHANGE {
                    self.populate_candidates(Some(0));
                }
            }
            ID_CB_BTN_ADD_PRIMARY if code == BN_CLICKED => self.handle_add(Column::Primary),
            ID_CB_BTN_ADD_OVERFLOW if code == BN_CLICKED => self.handle_add(Column::Overflow),
            ID_CB_BTN_UP if code == BN_CLICKED => self.handle_move(true),
            ID_CB_BTN_DOWN if code == BN_CLICKED => self.handle_move(false),
            ID_CB_BTN_REMOVE if code == BN_CLICKED => self.handle_remove(),
            ID_CB_BTN_SEPARATOR if code == BN_CLICKED => self.handle_separator(),
            ID_CB_BTN_RESET if code == BN_CLICKED => self.handle_reset(),
            ID_CB_BTN_ADD_PRIMARY
            | ID_CB_BTN_ADD_OVERFLOW
            | ID_CB_BTN_UP
            | ID_CB_BTN_DOWN
            | ID_CB_BTN_REMOVE
            | ID_CB_BTN_SEPARATOR
            | ID_CB_BTN_RESET => {}
            _ => return false,
        }
        true
    }

    fn on_list_item_changed(&self, _window: HWND, id: i32) -> bool {
        if id != ID_CB_CANDIDATES && id != ID_CB_LAYOUT {
            return false;
        }
        if !self.repopulating.get() {
            self.update_buttons();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 配置がパネルの枠（520×446）からはみ出さず、コントロールどうしが重ならない。
    #[test]
    fn the_controls_fit_inside_the_panel() {
        for &(id, x, y, width, height) in LAYOUT {
            assert!(x + width <= 520 - 8, "id={id} が右へはみ出す");
            assert!(y + height <= 446, "id={id} が下へはみ出す");
        }
        for (i, a) in LAYOUT.iter().enumerate() {
            for b in &LAYOUT[i + 1..] {
                let overlap =
                    a.1 < b.1 + b.3 && b.1 < a.1 + a.3 && a.2 < b.2 + b.4 && b.2 < a.2 + a.4;
                assert!(!overlap, "id={} と id={} が重なる", a.0, b.0);
            }
        }
    }

    /// 候補に出うる全コマンドのグリフがイメージリストの表に載っている（載っていないと
    /// アイコンの無い行になる）。
    #[test]
    fn every_candidate_glyph_is_in_the_table() {
        crate::tests::i18n::init_i18n();
        let table = glyph_table();
        let draft = CommandBarDraft::from_config(&Config::default());
        let items = draft
            .candidates("")
            .into_iter()
            .map(|c| c.item)
            .chain(draft.primary().iter().cloned())
            .chain(draft.overflow().iter().cloned())
            .chain([DraftItem::User("x".into())]);
        for item in items {
            if let Some(g) = item.glyph() {
                assert!(table.contains(&g), "{item:?} のグリフ {g:#x} が表に無い");
            }
        }
    }

    /// 編集してから OK すると `[command_bar]` を書き、何もしなければ書かない（実物のパネルで）。
    #[test]
    fn the_panel_writes_only_when_edited() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        crate::tests::i18n::init_i18n();
        let host = PanelHost::visible();
        let mut config = Config::default();
        let panel = create(host.container(), HFONT::default(), 96, &config).expect("create");

        panel.write_to_config(&mut config);
        assert_eq!(config.command_bar, None, "無変更では書かない");

        // 候補の先頭を選んで「帯に追加」。
        select_index(host.control(ID_CB_CANDIDATES), 0);
        assert!(panel.on_command(host.container(), ID_CB_BTN_ADD_PRIMARY, BN_CLICKED));
        panel.write_to_config(&mut config);
        let written = config.command_bar.clone().expect("編集したら書く");
        assert_eq!(written.primary.unwrap().len(), 9, "既定の 8 要素 + 1");

        // 検索欄を打っても並びの選択は残る（選んだ行の直後へ足す基準を失わない）。
        let layout = host.control(ID_CB_LAYOUT);
        select_index(layout, 2);
        let text = wide("refresh");
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                host.control(ID_CB_FILTER),
                windows::core::PCWSTR(text.as_ptr()),
            );
        }
        assert!(panel.on_command(host.container(), ID_CB_FILTER, EN_CHANGE));
        assert_eq!(selected_index(layout), Some(2), "検索で並びの選択が消えた");

        // 既定に戻すと、開いた時点（既定）と同じなので書かない。OK はダイアログを開いた時点の
        // config の複製へ書くので、ここでも元の config へ書かせる。
        assert!(panel.on_command(host.container(), ID_CB_BTN_RESET, BN_CLICKED));
        let mut fresh = Config::default();
        panel.write_to_config(&mut fresh);
        assert_eq!(fresh.command_bar, None);
    }
}
