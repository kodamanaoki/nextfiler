//! 似た名前のフォルダーへの自動仕分け（#1368）のプレビュー。
//!
//! 選んだ項目ごとに、照合（[`similar_name`](crate::domain::similar_name)）が選んだ仕分け先と
//! 一致度を一覧に出し、利用者がチェックで個別に外してから確定する。転送はここでは行わない
//! ——確定した「どの行をどのフォルダーへ」を返すだけで、投入は呼び出し側
//! （`FileOperationController::finish_similar_sort`）が通常の転送の合流点へ渡す。
//!
//! - **走査対象**（候補のフォルダーをどこから採るか）はコンボで選ぶ。切り替えたら照合を
//!   引き直し、チェックも候補の有無に合わせて置き直す（前の対象で外したチェックは持ち越さない
//!   ——行の仕分け先がまるごと変わるので、外した理由も同じとは限らない）。
//! - **候補の無い行**は「（候補なし）」と出してチェックを外し、付けられないようにする
//!   （`LVN_ITEMCHANGING` で拒否）。付けられると、押しても何も運ばない行が「選んだ」側に数えられる。
//! - **操作**（移動 / コピー）は毎回「移動」から始まる——散らかった場所を片付ける操作が主用途。
//!   出所から消せない選択（読み取り専用の場所・同期フォルダーのルート）ではコピーしか並べない。
//!
//! 行の組み立てと確定値は純関数（[`initial_checks`] / [`build_choice`] / [`sort_counts`]）へ
//! 落としてあり、Win32 のコントロールを作らずにテストできる（`transfer_report_dialog` と同じ形）。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_STATEIMAGEMASK, LVITEMW, LVM_DELETEALLITEMS,
    LVM_GETITEMSTATE, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVN_ITEMCHANGED, LVN_ITEMCHANGING, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NMHDR, NMLISTVIEW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, GetDlgItem,
    SM_CXVSCROLL, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::domain::similar_name::{SortItem, SortMatch, plan_sort};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

/// 候補のフォルダーを採る場所（走査対象）の 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortTarget {
    /// コンボに出す文言（解決済み）。
    pub label: String,
    /// 候補になりうるフォルダーの名前（その場所の直下）。
    pub folders: Vec<String>,
    /// 候補にしない `folders` の添字（仕分ける項目そのもの）。
    pub excluded: Vec<usize>,
}

/// ダイアログへ渡す材料。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortRequest {
    /// 仕分ける項目（選択の順）。
    pub items: Vec<SortItem>,
    /// 走査対象。先頭が初期値。空にはしない（呼び出し側が断る）。
    pub targets: Vec<SimilarSortTarget>,
    /// 移動を選べるか。偽ならコピーだけを並べる。
    pub move_allowed: bool,
}

/// 確定した仕分け。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortChoice {
    /// 選んだ走査対象（`targets` の添字）。
    pub target: usize,
    pub is_move: bool,
    /// 運ぶ行: `(items の添字, その対象の folders の添字)`。チェックの付いた行だけで、空にはならない。
    pub rows: Vec<(usize, usize)>,
}

/// 照合の結果からチェックの初期値を決める（候補のある行だけ付ける）。
pub fn initial_checks(plan: &[Option<SortMatch>]) -> Vec<bool> {
    plan.iter().map(Option::is_some).collect()
}

/// 確定値を組む。運ぶ行が 1 つも無ければ `None`（実行を押させない）。
pub fn build_choice(
    plan: &[Option<SortMatch>],
    checks: &[bool],
    target: usize,
    is_move: bool,
) -> Option<SimilarSortChoice> {
    let rows: Vec<(usize, usize)> = plan
        .iter()
        .enumerate()
        .filter(|(index, _)| checks.get(*index).copied().unwrap_or(false))
        .filter_map(|(index, m)| m.map(|m| (index, m.folder_index)))
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some(SimilarSortChoice {
        target,
        is_move,
        rows,
    })
}

/// 要約の件数: (運ぶ行, 仕分け先のフォルダー数, 候補の無い行)。
pub fn sort_counts(plan: &[Option<SortMatch>], checks: &[bool]) -> (usize, usize, usize) {
    let mut folders = std::collections::BTreeSet::new();
    let mut sorted = 0;
    let mut none = 0;
    for (index, m) in plan.iter().enumerate() {
        match m {
            None => none += 1,
            Some(m) if checks.get(index).copied().unwrap_or(false) => {
                sorted += 1;
                folders.insert(m.folder_index);
            }
            Some(_) => {}
        }
    }
    (sorted, folders.len(), none)
}

/// `LVN_ITEMCHANGING` で拒否すべきか: 候補の無い行にチェックが**新たに付く**変更だけ。
pub fn blocks_check(plan: &[Option<SortMatch>], item: i32, old_state: u32, new_state: u32) -> bool {
    let checked = |state: u32| (state & LVIS_STATEIMAGEMASK.0) >> 12 == 2;
    checked(new_state)
        && !checked(old_state)
        && usize::try_from(item)
            .ok()
            .and_then(|i| plan.get(i))
            .is_some_and(Option::is_none)
}

/// `LVN_ITEMCHANGED` がチェック（状態イメージ）の変化を含むか。
pub fn check_changed(changed: u32, old_state: u32, new_state: u32) -> bool {
    changed & LVIF_STATE.0 != 0 && (old_state ^ new_state) & LVIS_STATEIMAGEMASK.0 != 0
}

const ID_TARGET_LABEL: i32 = 101;
const ID_TARGET_COMBO: i32 = 102;
const ID_OP_LABEL: i32 = 103;
const ID_OP_COMBO: i32 = 104;
const ID_LISTVIEW: i32 = 105;
const ID_SUMMARY: i32 = 106;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

const COL_NAME: i32 = 0;
const COL_DEST: i32 = 1;
const COL_SCORE: i32 = 2;

// レイアウト（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 640;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const LABEL_W: i32 = 110;
const COMBO_DROPPED_H: i32 = 200;
const TARGET_Y: i32 = 12;
const TARGET_COMBO_W: i32 = CONTENT_W - LABEL_W;
const OP_Y: i32 = TARGET_Y + 32;
const OP_COMBO_W: i32 = 140;
const LIST_Y: i32 = OP_Y + 34;
const LIST_H: i32 = 260;
/// 仕分け先・一致度の列幅。名前列は残り。
const FIXED_COLUMN_WIDTHS: [i32; 2] = [200, 70];
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

/// 状態イメージの添字（1 = 未チェック、2 = チェック済み）を `LVIS_STATEIMAGEMASK` の位置へ。
fn state_image(checked: bool) -> u32 {
    (if checked { 2 } else { 1 }) << 12
}

fn control(window: HWND, ctrl_id: i32) -> Option<HWND> {
    unsafe { GetDlgItem(Some(window), ctrl_id).ok() }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Some(c) = control(window, ctrl_id) {
        unsafe {
            let _ = SetWindowTextW(c, &HSTRING::from(text));
        }
    }
}

fn add_string(combo: HWND, text: &str) {
    let wide = HSTRING::from(text);
    unsafe {
        let _ = SendMessageW(
            combo,
            CB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

fn combo_index(window: HWND, ctrl_id: i32) -> Option<usize> {
    let combo = control(window, ctrl_id)?;
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
    usize::try_from(index).ok()
}

fn set_combo_index(window: HWND, ctrl_id: i32, index: usize) {
    if let Some(combo) = control(window, ctrl_id) {
        unsafe {
            let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(index)), None);
        }
    }
}

struct DialogState {
    request: SimilarSortRequest,
    /// 今の走査対象での照合結果（`request.items` と同順・同数）。
    plan: Vec<Option<SortMatch>>,
    /// 行ごとのチェック。`LVN_ITEMCHANGED` で ListView から写す。
    ///
    /// 作り直し（[`rebuild`](Self::rebuild)）で ListView が同期に送る通知はここへ届かない——
    /// `rebuild` は `on_create` / `on_command` の中、つまり `dialog_wnd_proc` が状態を借りている
    /// 最中に走るので、再入した `WM_NOTIFY` は借用に失敗して `DefWindowProcW` へ落ちる。
    checks: Vec<bool>,
    result: Option<SimilarSortChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn target(window: HWND) -> usize {
        combo_index(window, ID_TARGET_COMBO).unwrap_or(0)
    }

    /// 操作コンボの並びは「移動、コピー」（移動を選べないときは「コピー」だけ）。
    fn is_move(&self, window: HWND) -> bool {
        self.request.move_allowed && combo_index(window, ID_OP_COMBO).unwrap_or(0) == 0
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        let label = |id: i32, text: &str, y: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(MARGIN_X, y + 3, LABEL_W, ROW_H)
                .id(id)
                .build()
        };
        let combo_style =
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32);
        let combo = |id: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .class(w!("COMBOBOX"))
                .style(combo_style)
                .rect(MARGIN_X + LABEL_W, y, w, COMBO_DROPPED_H)
                .id(id)
                .build()
        };

        label(
            ID_TARGET_LABEL,
            &crate::fl!("similar-sort-target-label"),
            TARGET_Y,
        )?;
        let target = combo(ID_TARGET_COMBO, TARGET_Y, TARGET_COMBO_W)?;
        for t in &self.request.targets {
            add_string(target, &t.label);
        }
        label(ID_OP_LABEL, &crate::fl!("similar-sort-op-label"), OP_Y)?;
        let op = combo(ID_OP_COMBO, OP_Y, OP_COMBO_W)?;
        if self.request.move_allowed {
            add_string(op, &crate::fl!("similar-sort-op-move"));
        }
        add_string(op, &crate::fl!("similar-sort-op-copy"));

        // チェックボックスで外す（`LVS_EX_CHECKBOXES`、`transfer_report_dialog` と同じ）。
        let lv = ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_X, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_CHECKBOXES) as isize,
                )),
            );
            // 名前列は残り幅。縦スクロールバーが出ても横スクロールにならないよう、その幅を引く。
            let scrollbar = GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
            let fixed: i32 = FIXED_COLUMN_WIDTHS.iter().map(|w| s(*w, dpi)).sum();
            let name_w = s(CONTENT_W, dpi) - fixed - scrollbar - s(4, dpi);
            let headers = [
                (crate::fl!("similar-sort-col-name"), name_w),
                (
                    crate::fl!("similar-sort-col-dest"),
                    s(FIXED_COLUMN_WIDTHS[0], dpi),
                ),
                (
                    crate::fl!("similar-sort-col-score"),
                    s(FIXED_COLUMN_WIDTHS[1], dpi),
                ),
            ];
            for (index, (header, width)) in headers.iter().enumerate() {
                let mut wide: Vec<u16> = header.encode_utf16().chain(std::iter::once(0)).collect();
                let mut col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH,
                    cx: *width,
                    pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut col as *mut _ as isize)),
                );
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_X, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("similar-sort-run"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_TARGET_LABEL,
                ID_TARGET_COMBO,
                ID_OP_LABEL,
                ID_OP_COMBO,
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_OK,
                ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    fn set_cell(lv: HWND, row: usize, col: i32, text: &str, insert: bool) {
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: row as i32,
            iSubItem: col,
            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
            cchTextMax: wide.len() as i32,
            ..Default::default()
        };
        let msg = if insert {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMW
        };
        unsafe {
            SendMessageW(
                lv,
                msg,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn set_checked(lv: HWND, row: usize, checked: bool) {
        let mut item = LVITEMW {
            stateMask: LVIS_STATEIMAGEMASK,
            state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_image(checked)),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn is_row_checked(lv: HWND, row: usize) -> bool {
        let state = unsafe {
            SendMessageW(
                lv,
                LVM_GETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(LVIS_STATEIMAGEMASK.0 as isize)),
            )
        };
        (state.0 as u32) >> 12 == 2
    }

    /// 今の走査対象で照合し直し、一覧とチェックを作り直す。
    fn rebuild(&mut self, window: HWND) {
        let target = Self::target(window);
        let Some(t) = self.request.targets.get(target) else {
            return;
        };
        self.plan = plan_sort(&self.request.items, &t.folders, &t.excluded);
        self.checks = initial_checks(&self.plan);
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        unsafe {
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
        }
        let none = crate::fl!("similar-sort-no-candidate");
        for (index, item) in self.request.items.iter().enumerate() {
            Self::set_cell(lv, index, COL_NAME, &item.name, true);
            let (dest, score) = match self.plan[index] {
                Some(m) => (
                    t.folders[m.folder_index].clone(),
                    format!("{}%", (m.score * 100.0).round() as u32),
                ),
                None => (none.clone(), String::new()),
            };
            Self::set_cell(lv, index, COL_DEST, &dest, false);
            Self::set_cell(lv, index, COL_SCORE, &score, false);
            Self::set_checked(lv, index, self.checks[index]);
        }
        self.refresh_summary(window);
    }

    /// 要約と実行ボタンの有効・無効を今のチェックに合わせる。
    fn refresh_summary(&self, window: HWND) {
        let (sorted, folders, none) = sort_counts(&self.plan, &self.checks);
        set_text(
            window,
            ID_SUMMARY,
            &crate::fl!(
                "similar-sort-summary",
                count = sorted,
                folders = folders,
                none = none
            ),
        );
        if let Some(ok) = control(window, ID_OK) {
            unsafe {
                let _ = EnableWindow(ok, sorted > 0);
            }
        }
    }

    /// 1 行のチェックの変化を `checks` へ写す（`LVN_ITEMCHANGED` の後）。
    ///
    /// **変わった行だけを読む。** 選択（ハイライト）の変化でも同じ通知が来るので、通知のたびに
    /// 全行を読み直すと、数千行で Ctrl+A を押しただけで行数の 2 乗の問い合わせになる。
    fn sync_check(&mut self, window: HWND, nm: &NMLISTVIEW) {
        if !check_changed(nm.uChanged.0, nm.uOldState, nm.uNewState) {
            return;
        }
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        let Some(index) = usize::try_from(nm.iItem).ok() else {
            // -1 は全行への変更。
            for (index, check) in self.checks.iter_mut().enumerate() {
                *check = Self::is_row_checked(lv, index);
            }
            self.refresh_summary(window);
            return;
        };
        if let Some(check) = self.checks.get_mut(index) {
            *check = Self::is_row_checked(lv, index);
        }
        self.refresh_summary(window);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        set_combo_index(window, ID_TARGET_COMBO, 0);
        set_combo_index(window, ID_OP_COMBO, 0);
        self.rebuild(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let Some(choice) = build_choice(
                    &self.plan,
                    &self.checks,
                    Self::target(window),
                    self.is_move(window),
                ) else {
                    return LRESULT(0);
                };
                self.result = Some(choice);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_TARGET_COMBO if code == CBN_SELCHANGE => self.rebuild(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // ListView の通知は WM_COMMAND に来ない（`duplicate_dialog` と同じ）。
        if message == WM_NOTIFY {
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize {
                if header.code == LVN_ITEMCHANGING {
                    // 候補の無い行にチェックを付ける変更を拒否する（TRUE で取り消し）。
                    let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    if blocks_check(&self.plan, nm.iItem, nm.uOldState, nm.uNewState) {
                        return Some(LRESULT(1));
                    }
                }
                if header.code == LVN_ITEMCHANGED {
                    let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    self.sync_check(window, nm);
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct SimilarSortDialog {
    parent: HWND,
}

impl SimilarSortDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 仕分けのプレビューを見せて確定させる。`None` は中断（キャンセル・閉じる）。
    pub fn show(&self, request: &SimilarSortRequest, h_font: HFONT) -> Option<SimilarSortChoice> {
        if request.targets.is_empty() {
            return None;
        }
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            request: request.clone(),
            plan: Vec::new(),
            checks: Vec::new(),
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("similar-sort-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerSimilarSortDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(folder_index: usize) -> Option<SortMatch> {
        Some(SortMatch {
            folder_index,
            score: 1.0,
        })
    }

    #[test]
    fn rows_without_candidate_start_unchecked() {
        assert_eq!(initial_checks(&[m(0), None, m(1)]), vec![true, false, true]);
    }

    #[test]
    fn choice_takes_only_checked_rows_with_candidate() {
        let plan = [m(0), None, m(1), m(0)];
        let choice = build_choice(&plan, &[true, true, false, true], 1, true).unwrap();
        assert_eq!(choice.rows, vec![(0, 0), (3, 0)]);
        assert_eq!(choice.target, 1);
        assert!(choice.is_move);
    }

    #[test]
    fn choice_is_none_when_nothing_checked() {
        assert_eq!(build_choice(&[m(0), None], &[false, true], 0, false), None);
    }

    #[test]
    fn counts_folders_once() {
        let plan = [m(0), m(0), m(2), None];
        assert_eq!(sort_counts(&plan, &[true, true, true, false]), (3, 2, 1));
        assert_eq!(sort_counts(&plan, &[false, true, false, false]), (1, 1, 1));
    }

    #[test]
    fn check_is_blocked_only_on_rows_without_candidate() {
        let plan = [m(0), None];
        let on = state_image(true);
        let off = state_image(false);
        assert!(blocks_check(&plan, 1, off, on));
        assert!(!blocks_check(&plan, 0, off, on));
        // 外す変更・状態の変わらない変更・範囲外は通す。
        assert!(!blocks_check(&plan, 1, on, off));
        assert!(!blocks_check(&plan, 1, off, off));
        assert!(!blocks_check(&plan, -1, off, on));
    }

    #[test]
    fn only_state_image_changes_count_as_check_changes() {
        let on = state_image(true);
        let off = state_image(false);
        assert!(check_changed(LVIF_STATE.0, off, on));
        // 選択（LVIS_SELECTED = 2）だけの変化はチェックの変化ではない。
        assert!(!check_changed(LVIF_STATE.0, off, off | 2));
        // 状態以外の変化（テキスト等）。
        assert!(!check_changed(LVIF_TEXT.0, off, on));
    }
}
