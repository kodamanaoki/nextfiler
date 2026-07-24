use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::file_system::{FileTimestamps, TimestampSupport};
use crate::presentation::components::date_time_picker::DateTimePicker;
use crate::presentation::components::specs::DateTimePickerOperation;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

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
const ROW0_Y: i32 = 20;
const BUTTON_AREA_TOP: i32 = ROW0_Y + ROW_SPACING * 2 + ROW_HEIGHT + 16; // 129
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 141
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 183

// 3 行（作成 / 更新 / アクセス）の順に固定。インデックスと FileTimestamps のフィールドが対応する。
const ROW_COUNT: usize = 3;
const CHK_IDS: [i32; ROW_COUNT] = [101, 103, 105];
const DTP_IDS: [i32; ROW_COUNT] = [102, 104, 106];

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
    dtp: Vec<DateTimePicker>,
    initial: FileTimestamps,
    support: TimestampSupport,
    result: Option<FileTimestamps>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<Vec<DateTimePicker>> {
        let dpi = self.dpi;
        let mut dtps = Vec::with_capacity(ROW_COUNT);

        for idx in 0..ROW_COUNT {
            let y = row_y(idx);
            // 「変更する」チェックボックス（BS_AUTOCHECKBOX）。
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&chk_label(idx))
                .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
                .rect(MARGIN_LEFT, y, CHK_WIDTH, ROW_HEIGHT)
                .id(CHK_IDS[idx])
                .build()?;

            // 日時ピッカー。
            let dtp = DateTimePicker::new(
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

        DialogHelper::apply_font_to_controls(window, &CHK_IDS, self.h_font);

        Ok(dtps)
    }

    /// チェック状態と FS 能力に応じて各行の活性を反映する。DTP はチェック時のみ有効。
    fn refresh_row_enabled(&self, idx: usize) {
        let supported = field_enabled(self.support, idx);
        let checked = is_checked(self.chk[idx]);
        unsafe {
            let _ = EnableWindow(self.chk[idx], supported);
            if let Some(dtp) = self.dtp.get(idx) {
                let _ = EnableWindow(dtp.get_handle(), supported && checked);
            }
        }
    }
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
            // 初期はすべて未チェック（据え置き）。能力に応じてチェックボックスを活性化。
            set_checked(self.chk[idx], false);
            self.refresh_row_enabled(idx);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if let Some(idx) = CHK_IDS.iter().position(|&c| c == id) {
            // チェックボックス切り替え: DTP の活性を追随させる。
            self.refresh_row_enabled(idx);
            return LRESULT(0);
        }

        if id == const_id::ID_OK {
            let mut ts = FileTimestamps::default();
            for idx in 0..ROW_COUNT {
                if field_enabled(self.support, idx) && is_checked(self.chk[idx]) {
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
            }
            self.result = Some(ts);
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
            let mut ids: Vec<i32> = CHK_IDS.to_vec();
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
    /// 変更不可の日時フィールドはチェックボックス/ピッカーが無効化される。戻り値は OK 時に
    /// 「チェックした種別のみ `Some`」の [`FileTimestamps`]、キャンセル時は `None`。
    pub fn show(
        &self,
        initial: FileTimestamps,
        support: TimestampSupport,
        h_font: HFONT,
    ) -> anyhow::Result<Option<FileTimestamps>> {
        let class_name = w!("NextFilerTimestampDialog");
        let title_str = crate::fl!("dialog-timestamp-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            chk: [HWND(std::ptr::null_mut()); ROW_COUNT],
            dtp: Vec::new(),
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
