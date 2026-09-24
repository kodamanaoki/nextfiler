//! タグの管理ダイアログ（#641 / #1317）——作成・改名・色変更・削除。
//!
//! 付与/解除はコンテキストメニューの「タグ」サブメニューが受け持つ。ここはタグ**定義**だけを
//! 扱う。保存（`tags.toml`）は呼び出し側（`TagController`）が閉じた後にまとめて行うので、
//! このダイアログはメモリ上の [`TagManager`] を書き換えて「変更したか」を返す。
//!
//! 一覧に色を**名前でも**出す（`作業中（赤）`）。色見本だけにすると、色を区別しづらい利用者に
//! 手掛かりが残らない（バッジの `label_key` を省かないのと同じ理由, #479）。
//!
//! 削除はそのタグの付与も落とすため、確認を挟む。付いている件数を文面に出すのは、
//! 「1 個も付いていないタグを消す」のと「50 件から外す」のとで判断が変わるため。
//!
//! 「一時タグ（終了時に破棄）」チェックボックス（#1769）——作成時にチェックしておくと
//! `TagManager::create_with` で一時タグとして作る。既存タグを選び、チェックを外して
//! 「更新」すると `TagManager::set_temporary` で通常タグへ昇格する（逆に、通常タグの
//! チェックを入れて一時へ降格することもできる）。保存はここでは行わず、呼び出し側が
//! ダイアログを閉じた後にまとめて行う。`TagManager::snapshot` は一時タグを除くので、
//! 昇格しない限りそのタグは `tags.toml` に載らない。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT,
    LB_SETCURSEL, LBN_SELCHANGE, MB_ICONWARNING, MB_YESNO, MESSAGEBOX_RESULT, MessageBoxW,
    SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::application::tag_manager::TagManager;
use crate::domain::tag::{TagColor, TagId, TagStore};
use crate::infrastructure::tag_aggregate_filesystem::tag_label;
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `BM_GETCHECK` / `BM_SETCHECK` の値（他のダイアログの前例と同じくローカル定数, #1769）。
const BST_CHECKED: usize = 1;

const ID_LISTBOX: i32 = 101;
const ID_LABEL_NAME: i32 = 102;
const ID_EDIT_NAME: i32 = 103;
const ID_LABEL_COLOR: i32 = 104;
const ID_COMBO_COLOR: i32 = 105;
const ID_BTN_ADD: i32 = 106;
const ID_BTN_UPDATE: i32 = 107;
const ID_BTN_DELETE: i32 = 108;
const ID_BTN_CLOSE: i32 = 109;
const ID_CHECK_TEMPORARY: i32 = 110;

const ALL_CONTROL_IDS: &[i32] = &[
    ID_LISTBOX,
    ID_LABEL_NAME,
    ID_EDIT_NAME,
    ID_LABEL_COLOR,
    ID_COMBO_COLOR,
    ID_CHECK_TEMPORARY,
    ID_BTN_ADD,
    ID_BTN_UPDATE,
    ID_BTN_DELETE,
    ID_BTN_CLOSE,
];

// レイアウト定数（96 DPI 基準）
const MARGIN: i32 = 12;
const LIST_X: i32 = MARGIN;
const LIST_Y: i32 = MARGIN;
const LIST_W: i32 = 260;
const LIST_H: i32 = 200;
const FIELD_X: i32 = LIST_X + LIST_W + MARGIN; // 284
const FIELD_W: i32 = 188;
const LABEL_H: i32 = 18;
const EDIT_H: i32 = 24;
const NAME_LABEL_Y: i32 = LIST_Y; // 12
const NAME_EDIT_Y: i32 = NAME_LABEL_Y + LABEL_H + 2; // 32
const COLOR_LABEL_Y: i32 = NAME_EDIT_Y + EDIT_H + 8; // 64
const COLOR_COMBO_Y: i32 = COLOR_LABEL_Y + LABEL_H + 2; // 84
/// ドロップダウンを開いたときの高さも含めた指定（COMBOBOX の作成規約）。
const COLOR_COMBO_DROPPED_H: i32 = 200;
const CHECK_Y: i32 = COLOR_COMBO_Y + EDIT_H + 8; // 116
const CHECK_H: i32 = 20;
const SMALL_BTN_GAP: i32 = 4;
const SMALL_BTN_W: i32 = (FIELD_W - SMALL_BTN_GAP * 2) / 3; // 60
const SMALL_BTN_H: i32 = 28;
const SMALL_BTN_Y: i32 = CHECK_Y + CHECK_H + 8; // 144
const DIALOG_CLIENT_W: i32 = FIELD_X + FIELD_W + MARGIN; // 484
const BUTTON_AREA_TOP: i32 = LIST_Y + LIST_H + MARGIN; // 224
const BTN_W: i32 = 96;
const BTN_H: i32 = 30;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + MARGIN; // 236
const BTN_CLOSE_X: i32 = DIALOG_CLIENT_W - MARGIN - BTN_W; // 376
const DIALOG_CLIENT_H: i32 = BUTTON_Y + BTN_H + MARGIN; // 278

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// タグ管理ダイアログを開く。戻り値は「定義を変更したか」（呼び出し側が保存の要否に使う）。
pub fn show(parent: HWND, store: &Arc<TagManager>, h_font: HFONT) -> bool {
    let dpi = unsafe {
        let d = GetDpiForWindow(parent);
        if d == 0 { 96 } else { d }
    };

    let state = Rc::new(RefCell::new(DialogState {
        changed: false,
        store: store.clone(),
        h_font,
        owned_font: None,
        dpi,
    }));
    let state_ptr = Rc::into_raw(state.clone());

    let title = crate::fl!("dialog-tags-title");
    let handle = DialogHelper::register_and_create_window(
        crate::presentation::dialogs::dialog_helper::WindowCreateParams {
            parent,
            class_name: w!("NextFilerTagManageDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_W, dpi),
            height: s(DIALOG_CLIENT_H, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        },
    )
    .inspect_err(|_e| unsafe {
        let _ = Rc::from_raw(state_ptr);
    });

    let handle = match handle {
        Ok(h) => h,
        Err(e) => {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return false;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);

    // `Rc::from_raw` で所有権を取り戻してから読む（取り戻さないと生成側の 1 個が漏れる）。
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow().changed
}

struct DialogState {
    changed: bool,
    store: Arc<TagManager>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
            .rect(LIST_X, LIST_Y, LIST_W, LIST_H)
            .id(ID_LISTBOX)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("STATIC"))
            .text(&crate::fl!("dialog-tags-label-name"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H)
            .id(ID_LABEL_NAME)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H)
            .id(ID_EDIT_NAME)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("STATIC"))
            .text(&crate::fl!("dialog-tags-label-color"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(FIELD_X, COLOR_LABEL_Y, FIELD_W, LABEL_H)
            .id(ID_LABEL_COLOR)
            .build()?;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | WINDOW_STYLE(
                        windows::Win32::UI::WindowsAndMessaging::CBS_DROPDOWNLIST as u32,
                    ),
            )
            .rect(FIELD_X, COLOR_COMBO_Y, FIELD_W, COLOR_COMBO_DROPPED_H)
            .id(ID_COMBO_COLOR)
            .build()?;
        for color in TagColor::ALL {
            add_string(combo, CB_ADDSTRING, &color_label(*color));
        }
        unsafe {
            let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(0)), None);
        }

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tags-temporary"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
            ))
            .rect(FIELD_X, CHECK_Y, FIELD_W, CHECK_H)
            .id(ID_CHECK_TEMPORARY)
            .build()?;

        for (index, (id, label_key, x)) in [
            (ID_BTN_ADD, "dialog-tags-btn-add", FIELD_X),
            (
                ID_BTN_UPDATE,
                "dialog-tags-btn-update",
                FIELD_X + SMALL_BTN_W + SMALL_BTN_GAP,
            ),
            (
                ID_BTN_DELETE,
                "dialog-tags-btn-delete",
                FIELD_X + (SMALL_BTN_W + SMALL_BTN_GAP) * 2,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::infrastructure::i18n::tr(label_key))
                .style(WS_CHILD | WS_VISIBLE)
                .rect(x, SMALL_BTN_Y, SMALL_BTN_W, SMALL_BTN_H)
                .id(id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-tags-btn-close"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(BTN_CLOSE_X, BUTTON_Y, BTN_W, BTN_H)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// 一覧を今のタグ定義で組み直し、`select` の位置を選び直す。
    fn populate(&self, window: HWND, select: Option<usize>) {
        let Ok(listbox) = (unsafe { GetDlgItem(Some(window), ID_LISTBOX) }) else {
            return;
        };
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        let tags = self.store.tags();
        for tag in &tags {
            add_string(
                listbox,
                LB_ADDSTRING,
                &format!("{}  ({})", tag_label(tag), color_label(tag.color)),
            );
        }
        // 削除で末尾が消えた場合は 1 つ手前へ寄せる。範囲外を渡すと選択なしになり、
        // 続けて「更新」を押しても何も起きない理由が画面から読めない。
        let index = select.map(|i| i.min(tags.len().saturating_sub(1)));
        if let Some(index) = index
            && !tags.is_empty()
        {
            unsafe {
                let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(index)), None);
            }
            self.load_fields(window, index);
        } else if tags.is_empty() {
            // 最後の 1 件を削除した直後。選択が無い状態で「一時タグ」だけ前の選択の値を
            // 残すと、次に押す「追加」へ意図せず引き継がれる（#1769）。
            if let Ok(check) = unsafe { GetDlgItem(Some(window), ID_CHECK_TEMPORARY) } {
                unsafe {
                    let _ = SendMessageW(check, BM_SETCHECK, Some(WPARAM(0)), None);
                }
            }
        }
    }

    /// 選択中のタグを右側の入力欄へ写す。
    fn load_fields(&self, window: HWND, index: usize) {
        let tags = self.store.tags();
        let Some(tag) = tags.get(index) else {
            return;
        };
        if let Ok(edit) = unsafe { GetDlgItem(Some(window), ID_EDIT_NAME) } {
            unsafe {
                let _ = SetWindowTextW(edit, &HSTRING::from(tag.name.as_str()));
            }
        }
        if let Ok(combo) = unsafe { GetDlgItem(Some(window), ID_COMBO_COLOR) } {
            let pos = TagColor::ALL
                .iter()
                .position(|c| *c == tag.color)
                .unwrap_or(0);
            unsafe {
                let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(pos)), None);
            }
        }
        if let Ok(check) = unsafe { GetDlgItem(Some(window), ID_CHECK_TEMPORARY) } {
            let state = if tag.temporary { BST_CHECKED } else { 0 };
            unsafe {
                let _ = SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), None);
            }
        }
    }

    fn selected_index(window: HWND) -> Option<usize> {
        let listbox = unsafe { GetDlgItem(Some(window), ID_LISTBOX) }.ok()?;
        let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
        (idx >= 0).then_some(idx as usize)
    }

    fn selected_tag_id(&self, window: HWND) -> Option<TagId> {
        let index = Self::selected_index(window)?;
        self.store.tags().get(index).map(|t| t.id.clone())
    }

    /// 名前欄の入力（前後の空白は落とす）。空なら `None`。
    fn entered_name(window: HWND) -> Option<String> {
        let edit = unsafe { GetDlgItem(Some(window), ID_EDIT_NAME) }.ok()?;
        let len = unsafe { GetWindowTextLengthW(edit) };
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let read = unsafe { GetWindowTextW(edit, &mut buf) };
        let name = String::from_utf16_lossy(&buf[..read as usize])
            .trim()
            .to_string();
        (!name.is_empty()).then_some(name)
    }

    fn selected_color(window: HWND) -> TagColor {
        let Ok(combo) = (unsafe { GetDlgItem(Some(window), ID_COMBO_COLOR) }) else {
            return TagColor::Gray;
        };
        let idx = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
        usize::try_from(idx)
            .ok()
            .and_then(|i| TagColor::ALL.get(i).copied())
            .unwrap_or(TagColor::Gray)
    }

    /// 「一時タグ」チェックボックスの状態（#1769）。
    fn temporary_checked(window: HWND) -> bool {
        let Ok(check) = (unsafe { GetDlgItem(Some(window), ID_CHECK_TEMPORARY) }) else {
            return false;
        };
        unsafe { SendMessageW(check, BM_GETCHECK, None, None).0 as usize == BST_CHECKED }
    }
}

impl DialogHandler for DialogState {
    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = unsafe { self.create_controls(window) } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        self.populate(window, Some(0));
        if let Ok(listbox) = unsafe { GetDlgItem(Some(window), ID_LISTBOX) } {
            unsafe {
                let _ = SetFocus(Some(listbox));
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_KEYDOWN && wparam.0 == VK_ESCAPE.0 as usize {
            DialogHelper::restore_parent_and_close(window);
            return Some(LRESULT(0));
        }
        None
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_LISTBOX => {
                // 拾うのは選択変更だけ。LISTBOX は `LBN_SETFOCUS` / `LBN_KILLFOCUS` /
                // `LBN_DBLCLK` も同じ id で送ってくるので、絞らないと一覧からフォーカスが
                // 出入りしただけで編集中の値が選択行の値へ戻る（#1946）。
                if code == LBN_SELCHANGE
                    && let Some(index) = Self::selected_index(window)
                {
                    self.load_fields(window, index);
                }
            }
            ID_BTN_ADD => {
                // 名前が空のままの「追加」は無視する。名前の無いタグは一覧で見分けが付かない。
                if let Some(name) = Self::entered_name(window) {
                    self.store.create_with(
                        &name,
                        Self::selected_color(window),
                        Self::temporary_checked(window),
                    );
                    self.changed = true;
                    let last = self.store.tags().len().saturating_sub(1);
                    self.populate(window, Some(last));
                }
            }
            ID_BTN_UPDATE => {
                if let (Some(tag), Some(name)) =
                    (self.selected_tag_id(window), Self::entered_name(window))
                {
                    let index = Self::selected_index(window);
                    let make_temporary = Self::temporary_checked(window);
                    let currently_temporary = self
                        .store
                        .tags()
                        .iter()
                        .find(|t| t.id == tag)
                        .map(|t| t.temporary)
                        .unwrap_or(false);
                    // 降格（通常 → 一時）だけ確認を挟む。一時タグはディスクへ保存されず、
                    // 終了時に付与ごと消えるため——削除の確認と同じ理由（#1769）。
                    //
                    // **確認はどの変更よりも先に取り、断られたら「更新」全体を取り消す。**
                    // 名前・色だけ先に反映すると、キャンセルした操作の一部が `changed` 経由で
                    // 閉じたときに保存される（PR#2248 レビュー P2）。入力欄は選択中のタグの
                    // 現在値へ戻し、何が反映されなかったかを画面から読めるようにする。
                    if !currently_temporary
                        && make_temporary
                        && !confirm_demote(window, &name, self.store.items_with(&tag).len())
                    {
                        if let Some(index) = index {
                            self.load_fields(window, index);
                        }
                        return LRESULT(0);
                    }
                    let updated = self.store.update(&tag, &name, Self::selected_color(window));
                    let temporary_changed = self.store.set_temporary(&tag, make_temporary);
                    if updated || temporary_changed {
                        self.changed = true;
                        self.populate(window, index);
                    }
                }
            }
            ID_BTN_DELETE => {
                if let Some(tag) = self.selected_tag_id(window) {
                    let index = Self::selected_index(window);
                    let tags = self.store.tags();
                    let name = tags
                        .iter()
                        .find(|t| t.id == tag)
                        .map(|t| t.name.clone())
                        .unwrap_or_default();
                    let assigned = self.store.items_with(&tag).len();
                    if confirm_delete(window, &name, assigned) {
                        self.store.delete(&tag);
                        self.changed = true;
                        self.populate(window, index);
                    }
                }
            }
            // 2 = IDCANCEL（`IsDialogMessageW` が VK_ESCAPE を変換して送ってくる場合）
            ID_BTN_CLOSE | 2 => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

        self.dpi = new_dpi;
        let dpi = new_dpi;
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, ALL_CONTROL_IDS, new_font);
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
        for (id, x, y, w, h) in control_rects() {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(w, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

/// 各コントロールの 96dpi 基準の矩形。生成と DPI 変更時の再配置が**同じ表**を読む
/// （別々に書くと、DPI を変えたときだけレイアウトが崩れる）。
fn control_rects() -> [(i32, i32, i32, i32, i32); 10] {
    [
        (ID_LISTBOX, LIST_X, LIST_Y, LIST_W, LIST_H),
        (ID_LABEL_NAME, FIELD_X, NAME_LABEL_Y, FIELD_W, LABEL_H),
        (ID_EDIT_NAME, FIELD_X, NAME_EDIT_Y, FIELD_W, EDIT_H),
        (ID_LABEL_COLOR, FIELD_X, COLOR_LABEL_Y, FIELD_W, LABEL_H),
        (
            ID_COMBO_COLOR,
            FIELD_X,
            COLOR_COMBO_Y,
            FIELD_W,
            COLOR_COMBO_DROPPED_H,
        ),
        (ID_CHECK_TEMPORARY, FIELD_X, CHECK_Y, FIELD_W, CHECK_H),
        (ID_BTN_ADD, FIELD_X, SMALL_BTN_Y, SMALL_BTN_W, SMALL_BTN_H),
        (
            ID_BTN_UPDATE,
            FIELD_X + SMALL_BTN_W + SMALL_BTN_GAP,
            SMALL_BTN_Y,
            SMALL_BTN_W,
            SMALL_BTN_H,
        ),
        (
            ID_BTN_DELETE,
            FIELD_X + (SMALL_BTN_W + SMALL_BTN_GAP) * 2,
            SMALL_BTN_Y,
            SMALL_BTN_W,
            SMALL_BTN_H,
        ),
        (ID_BTN_CLOSE, BTN_CLOSE_X, BUTTON_Y, BTN_W, BTN_H),
    ]
}

/// 色の表示名（i18n）。動的キーなので `fl!` ではなく `tr` で解決する。
fn color_label(color: TagColor) -> String {
    crate::infrastructure::i18n::tr(color.label_key())
}

/// LISTBOX / COMBOBOX へ 1 行足す。
fn add_string(control: HWND, message: u32, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SendMessageW(
            control,
            message,
            Some(WPARAM(0)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

/// 通常 → 一時への降格の確認（#1769）。降格すると `tags.toml` から即座に消え、終了時には
/// 付与ごと破棄される——削除の確認と同じ理由で、付与件数を文面に出す。
fn confirm_demote(window: HWND, name: &str, assigned: usize) -> bool {
    let text = crate::fl!(
        "dialog-tags-confirm-demote",
        name = name,
        count = assigned.to_string()
    );
    let title = crate::fl!("dialog-tags-confirm-demote-title");
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(6) // IDYES
}

/// 削除の確認。付与件数を出すのは、0 件のタグを消すのと 50 件から外すのとで判断が変わるため。
fn confirm_delete(window: HWND, name: &str, assigned: usize) -> bool {
    let text = crate::fl!(
        "dialog-tags-delete-confirm",
        name = name,
        count = assigned.to_string()
    );
    let title = crate::fl!("dialog-tags-delete-confirm-title");
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(6) // IDYES
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成と DPI 再配置が同じ表を読むこと。件数がずれると、追加したコントロールだけ
    /// DPI 変更で取り残される。
    #[test]
    fn every_control_has_a_rect() {
        let ids: Vec<i32> = control_rects().iter().map(|r| r.0).collect();
        assert_eq!(ids.len(), ALL_CONTROL_IDS.len());
        for id in ALL_CONTROL_IDS {
            assert!(ids.contains(id), "id={id} の矩形が無い");
        }
    }

    /// 右側の入力欄・ボタンがダイアログの内側に収まること。`COMBOBOX` の高さだけは
    /// ドロップダウンを含む指定なので対象外。
    #[test]
    fn controls_fit_inside_the_dialog() {
        for (id, x, y, w, h) in control_rects() {
            assert!(x >= 0 && x + w <= DIALOG_CLIENT_W, "id={id} が横にはみ出す");
            if id == ID_COMBO_COLOR {
                continue;
            }
            assert!(y >= 0 && y + h <= DIALOG_CLIENT_H, "id={id} が縦にはみ出す");
        }
    }

    /// 「一時タグ」チェックボックスは色コンボ（閉じた高さ）の下、小ボタン帯の上に収まり、
    /// どちらとも重ならないこと（#1769。詰め直したときの重なりで落ちる）。
    #[test]
    fn temporary_checkbox_sits_between_color_and_buttons() {
        let rects: Vec<(i32, i32, i32, i32, i32)> = control_rects().to_vec();
        let check = rects
            .iter()
            .find(|r| r.0 == ID_CHECK_TEMPORARY)
            .expect("ID_CHECK_TEMPORARY の矩形が無い");
        let (_, check_x, check_y, check_w, check_h) = *check;

        // 色コンボは開いたときの高さで宣言されているので、閉じたときの高さ（EDIT_H）で見る。
        let color_combo_bottom_closed = COLOR_COMBO_Y + EDIT_H;
        assert!(
            check_y >= color_combo_bottom_closed,
            "チェックボックスが色コンボと重なる"
        );

        let small_btn_top = rects
            .iter()
            .find(|r| r.0 == ID_BTN_ADD)
            .map(|r| r.2)
            .expect("ID_BTN_ADD の矩形が無い");
        assert!(
            check_y + check_h <= small_btn_top,
            "チェックボックスが小ボタン帯と重なる"
        );

        assert!(check_x >= 0 && check_x + check_w <= DIALOG_CLIENT_W);
    }
}
