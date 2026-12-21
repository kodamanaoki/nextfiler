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

// Layout constants (based on 96 DPI)
const MARGIN_LEFT: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // Right margin of the buttons (same value as dialog_helper)
/// A width in which the longest check box / radio text of every catalog fits (#2988); pinned by
/// `timestamp_text_fits_every_catalog`.
const CHK_WIDTH: i32 = 200;
const GAP: i32 = 8;
const DTP_X: i32 = MARGIN_LEFT + CHK_WIDTH + GAP; // 228
const DTP_WIDTH: i32 = 200;
const DIALOG_CLIENT_WIDTH: i32 = DTP_X + DTP_WIDTH + MARGIN_RIGHT; // 440
const ROW_HEIGHT: i32 = 25;
const ROW_SPACING: i32 = 34;

// Mode selection (#1465). The two radio buttons, the input field for the shift amount and the
// format hint sit above the rows for the three kinds.
const MODE0_Y: i32 = 16;
const MODE_SPACING: i32 = 30;
const MODE1_Y: i32 = MODE0_Y + MODE_SPACING; // 46
const HINT_X: i32 = MARGIN_LEFT;
const HINT_Y: i32 = MODE1_Y + ROW_HEIGHT + 6; // 77
const HINT_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - MARGIN_RIGHT; // 348
/// The number of lines reserved for the hint. **Counting the explicit line breaks is not
/// enough** — if one line does not fit in [`HINT_WIDTH`] it wraps and adds lines, and if the
/// reservation falls short the bottom edge is silently cut off outside the frame (#1384). That
/// every catalog fits is pinned by `the_hint_fits_the_reserved_height_in_every_catalog`.
const HINT_ROWS: i32 = 4;
const HINT_HEIGHT: i32 = LABEL_LINE_H * HINT_ROWS; // 80

const ROW0_Y: i32 = HINT_Y + HINT_HEIGHT + 14; // 171
const BUTTON_AREA_TOP: i32 = ROW0_Y + ROW_SPACING * 2 + ROW_HEIGHT + 16; // 280
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 292
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 334

// Fixed to the order of three rows (created / modified / accessed). The index corresponds to the
// fields of FileTimestamps.
const ROW_COUNT: usize = 3;
const CHK_IDS: [i32; ROW_COUNT] = [101, 103, 105];
const DTP_IDS: [i32; ROW_COUNT] = [102, 104, 106];
const ID_MODE_ABSOLUTE: i32 = 107;
const ID_MODE_RELATIVE: i32 = 108;
const ID_SHIFT_EDIT: i32 = 109;
const ID_SHIFT_HINT: i32 = 110;

/// The initial value of the shift amount. It **doubles as a sample of the format**, so it does not
/// start empty.
const ZERO_SHIFT: &str = "0:0:0 0:0:0";

/// The "way of changing" the dialog confirmed (#1465).
///
/// An absolute specification can hand the same new timestamp to every item, but a relative shift
/// **changes the new timestamp per item**, so no new timestamp is built here and only "which ones,
/// by how much" is returned. The actual timestamp is built by the applying side that holds the old
/// timestamps (`FilePropertiesController`); only the way the new timestamp is made differs by mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampChangeSpec {
    /// Absolute timestamps. `Some` only for the kinds that were checked.
    Absolute(FileTimestamps),
    /// A shift relative to the original timestamps. `kinds` are the kinds that were checked, and
    /// `shift` is the amount common to the three kinds.
    Relative {
        kinds: TimestampKinds,
        shift: TimestampShift,
    },
}

impl TimestampChangeSpec {
    /// The kinds to change. It can be asked the same way in either mode (the capture of the old
    /// timestamps looks only at this set, regardless of the mode).
    pub fn kinds(&self) -> TimestampKinds {
        match self {
            Self::Absolute(ts) => ts.kinds(),
            Self::Relative { kinds, .. } => *kinds,
        }
    }

    /// Whether this is a specification for which pressing does nothing (no kind at all / the shift
    /// amount is 0).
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

/// Whether the row index (0=created, 1=modified, 2=accessed) can be changed with this FS
/// capability (#939).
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

/// Takes out the initial timestamp that corresponds to the row index.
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
    /// The "Shift by" radio. The mode has this one check state as its single source and keeps no
    /// separate flag (having one would create routes that disagree with the screen).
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

        // Mode selection (#1465). The head of the group is "Set to", and the second is added to the
        // same group (`GroupMember::Radio` also drops `WS_TABSTOP`, so Tab stops only once in the
        // radio group).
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

        // The input field for the shift amount. Put it at the same x / width as the date-time
        // pickers so that the vertical lines align.
        // Without ES_AUTOHSCROLL, a single-line EDIT discards key input at the right edge of the
        // display width (#985).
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
            // The "Change" check box (BS_AUTOCHECKBOX).
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&chk_label(idx))
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
                .rect(MARGIN_LEFT, y, CHK_WIDTH, ROW_HEIGHT)
                .id(CHK_IDS[idx])
                .build()?;

            // The date-time picker.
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

        // OK/Cancel buttons (right-aligned).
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

    /// Whether "Shift by" is selected. The single source of the mode.
    fn is_relative(&self) -> bool {
        is_checked(self.mode_relative)
    }

    /// Reflects the enabled state of each row according to the check state and the FS capability.
    /// The DTP is enabled only when checked, and since a relative shift does not specify the
    /// timestamp itself it is **disabled regardless of the mode** (the check box stays alive as
    /// "which kinds to shift", so it is decided by the capability alone).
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

    /// Reflects the enabled state of the input fields according to the mode.
    fn refresh_mode(&self) {
        let relative = self.is_relative();
        unsafe {
            let _ = EnableWindow(self.shift_edit, relative);
        }
        for idx in 0..ROW_COUNT {
            self.refresh_row_enabled(idx);
        }
    }

    /// The set of kinds that are checked (and that the FS supports).
    fn checked_kinds(&self) -> TimestampKinds {
        let on = |idx: usize| field_enabled(self.support, idx) && is_checked(self.chk[idx]);
        TimestampKinds {
            created: on(0),
            modified: on(1),
            accessed: on(2),
        }
    }

    /// The value confirmed when OK is pressed. For an unreadable spelling it tells the user and
    /// returns `None` (the dialog does not close).
    ///
    /// If no kind is checked, the shift amount is not read — a specification for which pressing
    /// does nothing is the same for an absolute specification, and blaming the spelling of the
    /// input only here would give "I cleared every check and it still will not close".
    fn collect(&self, window: HWND) -> Option<TimestampChangeSpec> {
        let kinds = self.checked_kinds();

        if !self.is_relative() {
            let mut ts = FileTimestamps::default();
            for idx in 0..ROW_COUNT {
                if !field_enabled(self.support, idx) || !is_checked(self.chk[idx]) {
                    continue;
                }
                let Some(dtp) = self.dtp.get(idx) else {
                    continue;
                };
                let value = match dtp.get_system_time() {
                    Some(st) => match win32_system_time_to_system_time(st) {
                        Some(time) => Some(time),
                        // A date and time that cannot be set is reported without closing, the
                        // same as an unreadable shift amount (#3453).
                        None => {
                            DialogHelper::show_error_message(
                                window,
                                &crate::fl!("dialog-timestamp-title"),
                                &crate::fl!("dialog-timestamp-unrepresentable"),
                            );
                            dtp.set_focus();
                            return None;
                        }
                    },
                    None => None,
                };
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

/// All control ids other than `DateTimeField` (which draws itself and hands the font to itself).
///
/// The same list is used for applying the font and for re-applying it at a DPI change. If a
/// control were added to only one of them, some controls would keep the previous font only when
/// the DPI changes.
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
            // Initially everything is unchecked (left as is).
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
        // Initially absolute (the same screen as before #1465). Distribute the enabled states
        // according to the capability and the mode.
        if let Ok(absolute) = unsafe { GetDlgItem(Some(window), ID_MODE_ABSOLUTE) } {
            set_checked(absolute, true);
        }
        self.refresh_mode();
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if let Some(idx) = CHK_IDS.iter().position(|&c| c == id) {
            // Check box toggled: make the DTP's enabled state follow.
            self.refresh_row_enabled(idx);
            return LRESULT(0);
        }

        if id == ID_MODE_ABSOLUTE || id == ID_MODE_RELATIVE {
            // Mode switched: swap the enabled states of the date-time pickers and the shift amount.
            self.refresh_mode();
            return LRESULT(0);
        }

        if id == const_id::ID_OK {
            // An unreadable spelling is reported without closing (`collect` returns `None`).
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

        // Reposition the mode selection, the shift amount and the hint (#1465). The same coordinate
        // expressions as at creation are used.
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

        // Reposition the check boxes and the DTPs.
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

            // Reposition the buttons (right-aligned).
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

    /// Shows the bulk timestamp change dialog (#939).
    ///
    /// `initial` is the initial value of each date-time picker (normally the value of the focused
    /// item). `support` is the range the FS supports, and the check boxes / pickers of timestamp
    /// fields that cannot be changed are disabled. The return value is the
    /// [`TimestampChangeSpec`] on OK (for an absolute specification, a [`FileTimestamps`] that is
    /// `Some` only for the kinds that were checked; for a relative shift, the set of kinds and the
    /// shift amount), and `None` on Cancel.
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
    system_time_to_local_fields(&Local, st)
}

/// The body of [`system_time_to_win32_system_time`], with the time zone as a type so tests can
/// measure a zone behind UTC, where the first hours of 1601 UTC are still 1600 locally (#3462).
fn system_time_to_local_fields<Tz: TimeZone>(tz: &Tz, st: SystemTime) -> SYSTEMTIME {
    let dt = chrono::DateTime::<chrono::Utc>::from(st).with_timezone(tz);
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

/// The local date and time of a field as a `SystemTime`, or `None` if it cannot be set (#3453).
fn win32_system_time_to_system_time(st: SYSTEMTIME) -> Option<SystemTime> {
    local_fields_to_system_time(&Local, st)
}

/// The body of [`win32_system_time_to_system_time`], with the time zone as a type so tests can
/// measure a zone ahead of UTC and one with daylight saving time.
///
/// `None` for a date and time that cannot be set: one before 1601-01-01 00:00 **UTC** (the field
/// accepts the year 1601, which in a zone ahead of UTC starts in 1600 UTC, and the plain
/// conversion panicked there) and a wall-clock time skipped by daylight saving time (it used to
/// become the current time without a word). A time that occurs twice takes the earlier one, as a
/// shift does (`timestamp_shift::resolve_local`).
fn local_fields_to_system_time<Tz: TimeZone>(tz: &Tz, st: SYSTEMTIME) -> Option<SystemTime> {
    let naive = chrono::NaiveDate::from_ymd_opt(
        i32::from(st.wYear),
        u32::from(st.wMonth),
        u32::from(st.wDay),
    )?
    .and_hms_opt(
        u32::from(st.wHour),
        u32::from(st.wMinute),
        u32::from(st.wSecond),
    )?;
    let dt = tz.from_local_datetime(&naive).earliest()?;
    if dt.timestamp() < crate::domain::timestamp_shift::MIN_UNIX_SECONDS {
        return None;
    }
    crate::infrastructure::filetime_utils::datetime_to_system_time(&dt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::{
        assert_check_fits_in_every_catalog, assert_label_fits_in_every_catalog,
    };

    /// The format hint fits in the reserved height **including wrapping**, in every catalog, at
    /// every common DPI and with every font the dialog uses.
    ///
    /// Counting the explicit line breaks is meaningless — if one line exceeds [`HINT_WIDTH`] it
    /// wraps and adds lines, and if the reservation falls short the bottom edge is silently cut
    /// off outside the frame (#1384). It is the only place that explains the format, so it is made
    /// to fail here when the text is lengthened. The number of lines needed differs by language,
    /// so every catalog is measured.
    #[test]
    fn the_hint_fits_the_reserved_height_in_every_catalog() {
        assert_label_fits_in_every_catalog("dialog-timestamp-shift-hint", HINT_WIDTH, HINT_HEIGHT);
    }

    /// The check boxes and the mode radios fit their width in every catalog (#2988). A radio button
    /// cannot wrap (`needs_own_label`), so the width is what keeps the end of the text from being
    /// cut off.
    #[test]
    fn timestamp_text_fits_every_catalog() {
        for key in [
            "dialog-timestamp-created",
            "dialog-timestamp-modified",
            "dialog-timestamp-accessed",
            "dialog-timestamp-mode-absolute",
            "dialog-timestamp-mode-relative",
        ] {
            assert_check_fits_in_every_catalog(key, CHK_WIDTH);
        }
    }

    /// The initial value of the input field **doubles as a sample of the format**, so the parser
    /// must be able to read it.
    ///
    /// If only the sample is left behind when the syntax changes, the screen ends up recommending
    /// an "unreadable spelling".
    #[test]
    fn the_prefilled_shift_is_readable_and_means_no_change() {
        let shift = TimestampShift::parse(ZERO_SHIFT)
            .unwrap_or_else(|| panic!("{ZERO_SHIFT} is unreadable (sample and syntax disagree)"));
        assert!(shift.is_zero(), "the sample does not mean no change");
    }

    /// A "specification for which pressing does nothing" is caught by the same judgment in either
    /// mode.
    ///
    /// What corresponds to "nothing is checked" in an absolute specification is two things in a
    /// relative shift — the kinds are empty, or the shift amount is 0. Both fall to the side that
    /// returns without submitting.
    #[test]
    fn a_specification_that_changes_nothing_is_recognised_in_both_modes() {
        let modified = TimestampKinds {
            modified: true,
            ..Default::default()
        };
        let one_day = TimestampShift::parse("0:0:1 0:0:0").expect("readable");

        assert!(
            TimestampChangeSpec::Absolute(FileTimestamps::default()).is_no_change(),
            "an absolute specification with no kind at all changes nothing"
        );
        assert!(
            TimestampChangeSpec::Relative {
                kinds: TimestampKinds::default(),
                shift: one_day,
            }
            .is_no_change(),
            "with no kind at all, it changes nothing even if there is an amount"
        );
        assert!(
            TimestampChangeSpec::Relative {
                kinds: modified,
                shift: TimestampShift::default(),
            }
            .is_no_change(),
            "with an amount of 0, it changes nothing even if there are kinds"
        );
        assert!(
            !TimestampChangeSpec::Relative {
                kinds: modified,
                shift: one_day,
            }
            .is_no_change(),
            "it must not be judged as no change when there are both kinds and an amount"
        );
    }

    /// The way of asking for the kinds to change does not vary by mode (the grounds for the capture
    /// of the old timestamps needing only one).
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

    fn fields(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: y,
            wMonth: mo,
            wDay: d,
            wHour: h,
            wMinute: mi,
            wSecond: s,
            ..Default::default()
        }
    }

    /// In a zone ahead of UTC, the first hours of 1601 that the field accepts are still 1600 in
    /// UTC and cannot be set; the conversion used to panic there (#3453). The epoch itself
    /// (09:00 in UTC+9) can be set.
    #[test]
    fn a_local_time_before_the_filetime_epoch_is_unrepresentable() {
        let tz = chrono::FixedOffset::east_opt(9 * 3600).expect("UTC+9");
        assert_eq!(
            local_fields_to_system_time(&tz, fields(1601, 1, 1, 0, 0, 0)),
            None
        );
        assert_eq!(
            local_fields_to_system_time(&tz, fields(1601, 1, 1, 8, 59, 59)),
            None
        );
        let epoch = local_fields_to_system_time(&tz, fields(1601, 1, 1, 9, 0, 0))
            .expect("the FILETIME epoch can be set");
        let seconds_before_1970 = crate::domain::timestamp_shift::MIN_UNIX_SECONDS.unsigned_abs();
        assert_eq!(
            std::time::UNIX_EPOCH.duration_since(epoch).ok(),
            Some(std::time::Duration::from_secs(seconds_before_1970))
        );
    }

    /// In a zone behind UTC, a time just after the FILETIME epoch is 1600-12-31 locally. The
    /// field shows the first instant it can (1601-01-01 00:00:00), not 1601-12-31 as clamping
    /// only the year did, so OK writes a time off by the zone's offset at most (#3462).
    #[test]
    fn a_time_at_the_start_of_1601_utc_behind_utc_shows_the_first_instant() {
        use crate::presentation::components::date_time_field::model::DateTimeParts;

        let tz = chrono::FixedOffset::west_opt(5 * 3600).expect("UTC-5");
        let original = crate::infrastructure::filetime_utils::ticks_since_1601_to_system_time(1)
            .expect("one tick after the epoch");

        let local = system_time_to_local_fields(&tz, original);
        assert_eq!(
            (local.wYear, local.wMonth, local.wDay, local.wHour),
            (1600, 12, 31, 19),
            "the precondition: the time is still 1600 locally"
        );

        let shown = DateTimeParts::from_system_time(local).to_system_time();
        assert_eq!(
            (shown.wYear, shown.wMonth, shown.wDay),
            (1601, 1, 1),
            "the first day the field can show"
        );
        assert_eq!((shown.wHour, shown.wMinute, shown.wSecond), (0, 0, 0));

        let written = local_fields_to_system_time(&tz, shown).expect("can be set");
        let gap = written
            .duration_since(original)
            .expect("the clamp moves the time later");
        assert!(
            gap <= std::time::Duration::from_secs(5 * 3600),
            "off by no more than the zone offset: {gap:?}"
        );
    }

    /// A zone with daylight saving time for the test: UTC-5, and UTC-4 from 2026-03-08 07:00 UTC
    /// (local 02:00 to 03:00 is skipped) to 2026-11-01 06:00 UTC (local 01:00 to 02:00 occurs
    /// twice).
    #[derive(Clone, Copy, Debug)]
    struct DstZone;

    impl DstZone {
        fn offset(hours: i32) -> chrono::FixedOffset {
            chrono::FixedOffset::east_opt(hours * 3600).expect("offset")
        }

        fn at(mo: u32, d: u32, h: u32) -> chrono::NaiveDateTime {
            chrono::NaiveDate::from_ymd_opt(2026, mo, d)
                .and_then(|date| date.and_hms_opt(h, 0, 0))
                .expect("boundary")
        }
    }

    impl TimeZone for DstZone {
        type Offset = chrono::FixedOffset;

        fn from_offset(_offset: &chrono::FixedOffset) -> Self {
            DstZone
        }

        fn offset_from_local_date(
            &self,
            _local: &chrono::NaiveDate,
        ) -> chrono::MappedLocalTime<chrono::FixedOffset> {
            chrono::MappedLocalTime::Single(Self::offset(-5))
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::MappedLocalTime<chrono::FixedOffset> {
            use chrono::LocalResult::{Ambiguous, None, Single};
            if *local >= Self::at(3, 8, 2) && *local < Self::at(3, 8, 3) {
                None
            } else if *local >= Self::at(11, 1, 1) && *local < Self::at(11, 1, 2) {
                Ambiguous(Self::offset(-4), Self::offset(-5))
            } else if *local >= Self::at(3, 8, 3) && *local < Self::at(11, 1, 1) {
                Single(Self::offset(-4))
            } else {
                Single(Self::offset(-5))
            }
        }

        fn offset_from_utc_date(&self, _utc: &chrono::NaiveDate) -> chrono::FixedOffset {
            Self::offset(-5)
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> chrono::FixedOffset {
            if *utc >= Self::at(3, 8, 7) && *utc < Self::at(11, 1, 6) {
                Self::offset(-4)
            } else {
                Self::offset(-5)
            }
        }
    }

    /// A wall-clock time skipped by daylight saving time cannot be set (it used to become the
    /// current time without a word), and one that occurs twice takes the earlier instant, as a
    /// shift does (#3453).
    #[test]
    fn a_skipped_time_is_unrepresentable_and_a_repeated_one_takes_the_earlier() {
        assert_eq!(
            local_fields_to_system_time(&DstZone, fields(2026, 3, 8, 2, 30, 0)),
            None,
            "02:30 on the day summer time starts does not exist"
        );

        let repeated = local_fields_to_system_time(&DstZone, fields(2026, 11, 1, 1, 30, 0))
            .expect("01:30 on the day summer time ends exists");
        let earlier = chrono::Utc
            .with_ymd_and_hms(2026, 11, 1, 5, 30, 0)
            .single()
            .expect("05:30 UTC");
        assert_eq!(repeated, SystemTime::from(earlier));
    }
}
