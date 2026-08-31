use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, ES_AUTOHSCROLL, GetDlgItem,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::file_system::{FileTimestamps, TimestampKinds, TimestampSupport};
use crate::domain::timestamp_shift::TimestampShift;
use crate::presentation::components::date_time_field::DateTimeField;
use crate::presentation::components::specs::DateTimeFieldOperation;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 380;
const MARGIN_LEFT: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // ボタン右端マージン（dialog_helper と同値）
const CHK_WIDTH: i32 = 140; // 「アクセス日時を変更」が収まる幅
const GAP: i32 = 8;
const DTP_X: i32 = MARGIN_LEFT + CHK_WIDTH + GAP; // 168
const DTP_WIDTH: i32 = DIALOG_CLIENT_WIDTH - DTP_X - MARGIN_RIGHT; // 200
const ROW_HEIGHT: i32 = 25;
const ROW_SPACING: i32 = 34;

// モード選択（#1465）。ラジオ 2 つ・シフト量の入力欄・書式のヒントが 3 種の行より上に載る。
const MODE0_Y: i32 = 16;
const MODE_SPACING: i32 = 30;
const MODE1_Y: i32 = MODE0_Y + MODE_SPACING; // 46
const HINT_X: i32 = MARGIN_LEFT;
const HINT_Y: i32 = MODE1_Y + ROW_HEIGHT + 6; // 77
const HINT_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - MARGIN_RIGHT; // 348
/// ヒントの予約行数。**明示的な改行を数えるだけでは足りない**——1 本が [`HINT_WIDTH`] に
/// 収まらなければ折り返して行を増やし、予約が足りなければ下端が枠の外へ静かに切れる（#1384）。
/// ja / en とも収まることは `the_hint_fits_the_reserved_height_in_both_languages` が縛る。
const HINT_ROWS: i32 = 3;
const HINT_HEIGHT: i32 = LABEL_LINE_H * HINT_ROWS; // 60

const ROW0_Y: i32 = HINT_Y + HINT_HEIGHT + 14; // 151
const BUTTON_AREA_TOP: i32 = ROW0_Y + ROW_SPACING * 2 + ROW_HEIGHT + 16; // 260
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 272
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 314

// 3 行（作成 / 更新 / アクセス）の順に固定。インデックスと FileTimestamps のフィールドが対応する。
const ROW_COUNT: usize = 3;
const CHK_IDS: [i32; ROW_COUNT] = [101, 103, 105];
const DTP_IDS: [i32; ROW_COUNT] = [102, 104, 106];
const ID_MODE_ABSOLUTE: i32 = 107;
const ID_MODE_RELATIVE: i32 = 108;
const ID_SHIFT_EDIT: i32 = 109;
const ID_SHIFT_HINT: i32 = 110;

/// シフト量の初期値。**書式の見本を兼ねる**ので、空欄では始めない。
const ZERO_SHIFT: &str = "0:0:0 0:0:0";

/// ダイアログが確定した「変更のしかた」（#1465）。
///
/// 絶対指定は全項目へ同じ新日時を配れるが、相対シフトは**項目ごとに新日時が変わる**ので、
/// ここでは新日時を作らず「どれを、どれだけずらすか」だけを返す。実際の日時を組み立てるのは
/// 旧日時を持っている適用側（`FilePropertiesController`）で、モードによって新日時の作り方
/// だけが分かれる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampChangeSpec {
    /// 絶対日時。チェックした種別のみ `Some`。
    Absolute(FileTimestamps),
    /// 元の日時からの相対シフト。`kinds` はチェックした種別で、`shift` は 3 種に共通の量。
    Relative {
        kinds: TimestampKinds,
        shift: TimestampShift,
    },
}

impl TimestampChangeSpec {
    /// 変更する種別。どちらのモードでも同じ問い方ができるようにしておく（旧日時の捕捉は
    /// モードに関わらずこの集合だけを見る）。
    pub fn kinds(&self) -> TimestampKinds {
        match self {
            Self::Absolute(ts) => ts.kinds(),
            Self::Relative { kinds, .. } => *kinds,
        }
    }

    /// 押しても何も起きない指定か（種別が 1 つも無い / シフト量が 0）。
    pub fn is_no_change(&self) -> bool {
        match self {
            Self::Absolute(ts) => !ts.kinds().any(),
            Self::Relative { kinds, shift } => !kinds.any() || shift.is_zero(),
        }
    }
}

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn row_y(idx: usize) -> i32 {
    ROW0_Y + ROW_SPACING * idx as i32
}

/// 行インデックス（0=作成, 1=更新, 2=アクセス）がこの FS 能力で変更可能か（#939）。
fn field_enabled(support: TimestampSupport, idx: usize) -> bool {
    matches!(
        (support, idx),
        (TimestampSupport::All, _) | (TimestampSupport::ModifiedOnly, 1)
    )
}

fn chk_label(idx: usize) -> String {
    match idx {
        0 => crate::fl!("dialog-timestamp-created"),
        1 => crate::fl!("dialog-timestamp-modified"),
        _ => crate::fl!("dialog-timestamp-accessed"),
    }
}

/// 行インデックスに対応する初期日時を取り出す。
fn initial_for(initial: &FileTimestamps, idx: usize) -> Option<SystemTime> {
    match idx {
        0 => initial.created,
        1 => initial.modified,
        _ => initial.accessed,
    }
}

struct DialogState {
    window: HWND,
    chk: [HWND; ROW_COUNT],
    dtp: Vec<DateTimeField>,
    /// 「日時をずらす」ラジオ。モードはこの 1 つのチェック状態が単一ソースで、別のフラグを
    /// 持たない（持つと画面と食い違う経路が生まれる）。
    mode_relative: HWND,
    shift_edit: HWND,
    initial: FileTimestamps,
    support: TimestampSupport,
    result: Option<TimestampChangeSpec>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<Vec<DateTimeField>> {
        let dpi = self.dpi;
        let mut dtps = Vec::with_capacity(ROW_COUNT);

        // モード選択（#1465）。群の先頭が「日時を指定」で、2 つ目は同じ群に足す
        // （`GroupMember::Radio` は `WS_TABSTOP` も落とすので、Tab はラジオ群で 1 回だけ止まる）。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-timestamp-mode-absolute"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32))
            .rect(MARGIN_LEFT, MODE0_Y, CHK_WIDTH, ROW_HEIGHT)
            .id(ID_MODE_ABSOLUTE)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-timestamp-mode-relative"))
            .group_member(GroupMember::Radio)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32))
            .rect(MARGIN_LEFT, MODE1_Y, CHK_WIDTH, ROW_HEIGHT)
            .id(ID_MODE_RELATIVE)
            .build()?;

        // シフト量の入力欄。日時ピッカーと同じ x / 幅に置いて縦の線を揃える。
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .text(ZERO_SHIFT)
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .rect(DTP_X, MODE1_Y, DTP_WIDTH, ROW_HEIGHT)
            .id(ID_SHIFT_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("dialog-timestamp-shift-hint"))
            .rect(HINT_X, HINT_Y, HINT_WIDTH, HINT_HEIGHT)
            .id(ID_SHIFT_HINT)
            .build()?;

        for idx in 0..ROW_COUNT {
            let y = row_y(idx);
            // 「変更する」チェックボックス（BS_AUTOCHECKBOX）。
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&chk_label(idx))
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
                .rect(MARGIN_LEFT, y, CHK_WIDTH, ROW_HEIGHT)
                .id(CHK_IDS[idx])
                .build()?;

            // 日時ピッカー。
            let dtp = DateTimeField::new(
                window,
                DTP_IDS[idx],
                s(DTP_X, dpi),
                s(y, dpi),
                s(DTP_WIDTH, dpi),
                s(ROW_HEIGHT, dpi),
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = crate::fl!("label-datetime-picker"),
                    message = e.to_string()
                ))
            })?;
            dtp.set_format("yyyy-MM-dd HH:mm:ss");
            let init = initial_for(&self.initial, idx).unwrap_or_else(SystemTime::now);
            dtp.set_system_time(system_time_to_win32_system_time(init));
            dtp.apply_font(self.h_font);
            dtps.push(dtp);
        }

        // OK/Cancel ボタン（右揃え）。
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_ok,
            s(BUTTON_Y, dpi),
            x_cancel,
            s(BUTTON_Y, dpi),
            self.h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &non_dtp_ids(), self.h_font);

        Ok(dtps)
    }

    /// 「日時をずらす」が選ばれているか。モードの単一ソース。
    fn is_relative(&self) -> bool {
        is_checked(self.mode_relative)
    }

    /// チェック状態と FS 能力に応じて各行の活性を反映する。DTP はチェック時のみ有効で、
    /// 相対シフトでは日時そのものを指定しないので**モードに関わらず無効**（チェックボックスは
    /// 「どの種別をずらすか」として生きるので、こちらは能力だけで決まる）。
    fn refresh_row_enabled(&self, idx: usize) {
        let supported = field_enabled(self.support, idx);
        let checked = is_checked(self.chk[idx]);
        let relative = self.is_relative();
        unsafe {
            let _ = EnableWindow(self.chk[idx], supported);
            if let Some(dtp) = self.dtp.get(idx) {
                let _ = EnableWindow(dtp.get_handle(), supported && checked && !relative);
            }
        }
    }

    /// モードに応じて入力欄の活性を反映する。
    fn refresh_mode(&self) {
        let relative = self.is_relative();
        unsafe {
            let _ = EnableWindow(self.shift_edit, relative);
        }
        for idx in 0..ROW_COUNT {
            self.refresh_row_enabled(idx);
        }
    }

    /// チェックされている（かつ FS が対応している）種別の集合。
    fn checked_kinds(&self) -> TimestampKinds {
        let on = |idx: usize| field_enabled(self.support, idx) && is_checked(self.chk[idx]);
        TimestampKinds {
            created: on(0),
            modified: on(1),
            accessed: on(2),
        }
    }

    /// OK が押されたときの確定値。読めない綴りのときは知らせて `None`（ダイアログは閉じない）。
    ///
    /// 種別が 1 つもチェックされていなければシフト量は読まない——押しても何も起きない指定なのは
    /// 絶対指定でも同じで、そちらだけ入力の綴りを咎めると「チェックを全部外したのに閉じられない」
    /// になる。
    fn collect(&self, window: HWND) -> Option<TimestampChangeSpec> {
        let kinds = self.checked_kinds();

        if !self.is_relative() {
            let mut ts = FileTimestamps::default();
            for idx in 0..ROW_COUNT {
                if !field_enabled(self.support, idx) || !is_checked(self.chk[idx]) {
                    continue;
                }
                let value = self
                    .dtp
                    .get(idx)
                    .and_then(|dtp| dtp.get_system_time())
                    .map(win32_system_time_to_system_time);
                match idx {
                    0 => ts.created = value,
                    1 => ts.modified = value,
                    _ => ts.accessed = value,
                }
            }
            return Some(TimestampChangeSpec::Absolute(ts));
        }

        if !kinds.any() {
            return Some(TimestampChangeSpec::Relative {
                kinds,
                shift: TimestampShift::default(),
            });
        }

        match TimestampShift::parse(&read_edit(self.shift_edit)) {
            Some(shift) => Some(TimestampChangeSpec::Relative { kinds, shift }),
            None => {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("dialog-timestamp-title"),
                    &crate::fl!("dialog-timestamp-shift-invalid"),
                );
                unsafe {
                    let _ = SetFocus(Some(self.shift_edit));
                }
                None
            }
        }
    }
}

/// `DateTimeField`（自前描画で font を自分に配る）以外の全コントロール id。
///
/// フォント適用と DPI 変更時の再適用で同じ一覧を使う。片方だけに足すと、DPI を変えたときだけ
/// 一部のコントロールが前のフォントのままになる。
fn non_dtp_ids() -> Vec<i32> {
    let mut ids = CHK_IDS.to_vec();
    ids.extend_from_slice(&[
        ID_MODE_ABSOLUTE,
        ID_MODE_RELATIVE,
        ID_SHIFT_EDIT,
        ID_SHIFT_HINT,
    ]);
    ids
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 != 0 }
}

fn set_checked(hwnd: HWND, checked: bool) {
    let v = if checked { 1 } else { 0 };
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(v)), Some(LPARAM(0)));
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;

        let dtps = match self.create_controls(window) {
            Ok(d) => d,
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
        };
        self.dtp = dtps;
        for (idx, &chk_id) in CHK_IDS.iter().enumerate() {
            if let Ok(chk) = unsafe { GetDlgItem(Some(window), chk_id) } {
                self.chk[idx] = chk;
            }
            // 初期はすべて未チェック（据え置き）。
            set_checked(self.chk[idx], false);
        }
        for (id, slot) in [
            (ID_MODE_RELATIVE, &mut self.mode_relative),
            (ID_SHIFT_EDIT, &mut self.shift_edit),
        ] {
            if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), id) } {
                *slot = ctrl;
            }
        }
        // 初期は絶対指定（#1465 以前と同じ画面）。能力とモードに応じて活性を配る。
        if let Ok(absolute) = unsafe { GetDlgItem(Some(window), ID_MODE_ABSOLUTE) } {
            set_checked(absolute, true);
        }
        self.refresh_mode();
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if let Some(idx) = CHK_IDS.iter().position(|&c| c == id) {
            // チェックボックス切り替え: DTP の活性を追随させる。
            self.refresh_row_enabled(idx);
            return LRESULT(0);
        }

        if id == ID_MODE_ABSOLUTE || id == ID_MODE_RELATIVE {
            // モード切り替え: 日時ピッカーとシフト量の活性を入れ替える。
            self.refresh_mode();
            return LRESULT(0);
        }

        if id == const_id::ID_OK {
            // 読めない綴りは閉じずに知らせる（`collect` が `None`）。
            let Some(spec) = self.collect(window) else {
                return LRESULT(0);
            };
            self.result = Some(spec);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            self.result = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids: Vec<i32> = non_dtp_ids();
            ids.extend_from_slice(&DTP_IDS);
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            for dtp in &self.dtp {
                dtp.apply_font(new_font);
            }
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

        // モード選択・シフト量・ヒントを再配置（#1465）。生成時と同じ座標式を使う。
        unsafe {
            for (ctrl_id, x, y, w, h) in [
                (
                    ID_MODE_ABSOLUTE,
                    MARGIN_LEFT,
                    MODE0_Y,
                    CHK_WIDTH,
                    ROW_HEIGHT,
                ),
                (
                    ID_MODE_RELATIVE,
                    MARGIN_LEFT,
                    MODE1_Y,
                    CHK_WIDTH,
                    ROW_HEIGHT,
                ),
                (ID_SHIFT_EDIT, DTP_X, MODE1_Y, DTP_WIDTH, ROW_HEIGHT),
                (ID_SHIFT_HINT, HINT_X, HINT_Y, HINT_WIDTH, HINT_HEIGHT),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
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

        // チェックボックスと DTP を再配置。
        unsafe {
            for (idx, &chk_id) in CHK_IDS.iter().enumerate() {
                let y = row_y(idx);
                if let Ok(chk) = GetDlgItem(Some(window), chk_id) {
                    let _ = SetWindowPos(
                        chk,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(CHK_WIDTH, dpi),
                        s(ROW_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                if let Some(dtp) = self.dtp.get(idx) {
                    dtp.resize(
                        s(DTP_X, dpi),
                        s(y, dpi),
                        s(DTP_WIDTH, dpi),
                        s(ROW_HEIGHT, dpi),
                    );
                }
            }

            // ボタン再配置（右揃え）。
            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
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

pub struct TimestampDialog {
    parent: HWND,
}

impl TimestampDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 一括タイムスタンプ変更ダイアログを表示する（#939）。
    ///
    /// `initial` は各日時ピッカーの初期値（通常はフォーカス項目の値）。`support` は FS の対応範囲で、
    /// 変更不可の日時フィールドはチェックボックス/ピッカーが無効化される。戻り値は OK 時の
    /// [`TimestampChangeSpec`]（絶対指定なら「チェックした種別のみ `Some`」の
    /// [`FileTimestamps`]、相対シフトなら種別の集合とシフト量）、キャンセル時は `None`。
    pub fn show(
        &self,
        initial: FileTimestamps,
        support: TimestampSupport,
        h_font: HFONT,
    ) -> anyhow::Result<Option<TimestampChangeSpec>> {
        let class_name = w!("NextFilerTimestampDialog");
        let title_str = crate::fl!("dialog-timestamp-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            chk: [HWND(std::ptr::null_mut()); ROW_COUNT],
            dtp: Vec::new(),
            mode_relative: HWND(std::ptr::null_mut()),
            shift_edit: HWND(std::ptr::null_mut()),
            initial,
            support,
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: s(DIALOG_CLIENT_WIDTH, dpi),
                height: s(DIALOG_CLIENT_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result;
        Ok(result)
    }
}

fn system_time_to_win32_system_time(st: SystemTime) -> SYSTEMTIME {
    let dt = chrono::DateTime::<Local>::from(st);
    SYSTEMTIME {
        wYear: dt.year() as u16,
        wMonth: dt.month() as u16,
        wDay: dt.day() as u16,
        wHour: dt.hour() as u16,
        wMinute: dt.minute() as u16,
        wSecond: dt.second() as u16,
        wMilliseconds: 0,
        ..Default::default()
    }
}

fn win32_system_time_to_system_time(st: SYSTEMTIME) -> SystemTime {
    let dt = Local
        .with_ymd_and_hms(
            st.wYear as i32,
            st.wMonth as u32,
            st.wDay as u32,
            st.wHour as u32,
            st.wMinute as u32,
            st.wSecond as u32,
        )
        .single()
        .unwrap_or_else(Local::now);
    dt.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::{estimated_label_rows, ftl_message};

    /// 書式のヒントは**折り返しを含めて**予約した高さに収まる（ja / en の両方で）。
    ///
    /// 明示的な改行を数えても意味がない——1 本が [`HINT_WIDTH`] を超えれば折り返して行を増やし、
    /// 予約が足りなければ下端が枠の外へ静かに切れる（#1384）。書式を説明する唯一の場所なので、
    /// 文言を伸ばしたらここで落ちるようにしておく。必要な行数は言語で違うので両方を測る。
    #[test]
    fn the_hint_fits_the_reserved_height_in_both_languages() {
        for locale in ["ja", "en"] {
            let text = ftl_message(locale, "dialog-timestamp-shift-hint");
            let needed = estimated_label_rows(&text, HINT_WIDTH);
            assert!(
                needed <= HINT_ROWS,
                "{locale} のヒントが {needed} 行になる（予約は {HINT_ROWS} 行）: {text}"
            );
        }
    }

    /// 入力欄の初期値は**書式の見本を兼ねる**ので、パーサーが読めなければならない。
    ///
    /// 構文を変えたときに見本だけが取り残されると、画面が「読めない綴り」を勧めることになる。
    #[test]
    fn the_prefilled_shift_is_readable_and_means_no_change() {
        let shift = TimestampShift::parse(ZERO_SHIFT)
            .unwrap_or_else(|| panic!("{ZERO_SHIFT} を読めない（見本と構文が食い違っている）"));
        assert!(shift.is_zero(), "見本が変更なしを表していない");
    }

    /// 「押しても何も起きない指定」はモードによらず同じ判定で拾う。
    ///
    /// 絶対指定の「1 つもチェックしていない」に相当するのが、相対シフトでは 2 つある——
    /// 種別が空、またはシフト量が 0。どちらも投入せずに戻る側へ倒す。
    #[test]
    fn a_specification_that_changes_nothing_is_recognised_in_both_modes() {
        let modified = TimestampKinds {
            modified: true,
            ..Default::default()
        };
        let one_day = TimestampShift::parse("0:0:1 0:0:0").expect("読める");

        assert!(
            TimestampChangeSpec::Absolute(FileTimestamps::default()).is_no_change(),
            "種別が 1 つも無い絶対指定は変更にならない"
        );
        assert!(
            TimestampChangeSpec::Relative {
                kinds: TimestampKinds::default(),
                shift: one_day,
            }
            .is_no_change(),
            "種別が 1 つも無ければ、量があっても変更にならない"
        );
        assert!(
            TimestampChangeSpec::Relative {
                kinds: modified,
                shift: TimestampShift::default(),
            }
            .is_no_change(),
            "量が 0 なら、種別があっても変更にならない"
        );
        assert!(
            !TimestampChangeSpec::Relative {
                kinds: modified,
                shift: one_day,
            }
            .is_no_change(),
            "種別も量もあるのに変更なしと判定してはならない"
        );
    }

    /// 変更する種別の問い方はモードで変わらない（旧日時の捕捉が 1 つで済むことの根拠）。
    #[test]
    fn the_kinds_to_change_read_the_same_in_both_modes() {
        let kinds = TimestampKinds {
            modified: true,
            ..Default::default()
        };
        let absolute = TimestampChangeSpec::Absolute(FileTimestamps {
            modified: Some(SystemTime::now()),
            ..Default::default()
        });

        assert_eq!(absolute.kinds(), kinds);
        assert_eq!(
            TimestampChangeSpec::Relative {
                kinds,
                shift: TimestampShift::default(),
            }
            .kinds(),
            kinds
        );
    }
}
