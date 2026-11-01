//! The keyboard shortcuts list (cheat sheet) dialog (#906, `F1`).
//!
//! It holds no content to display at all. The rows are built by
//! [`cheat_sheet::build`](crate::presentation::keyboard::cheat_sheet::build) from the binding table
//! and the command registry, and this module is only the "container" that pours them into a
//! `SysListView32`.
//!
//! ## Choosing the container
//!
//! As with the other 19 kinds, it goes on the route of [`DialogHelper::register_and_create_window`]
//! + [`dialog_wnd_proc`]. That way `dialog_theme::apply_to_dialog` runs right after `WM_CREATE`,
//! and following dark mode (#903) and high contrast (#905) comes **without writing anything for
//! this screen** (including the darkening of the `SysListView32` and the header's
//! `DarkMode_ItemsView`).
//!
//! The category headings are shown with the ListView's **group view** (`LVM_ENABLEGROUPVIEW`). If a
//! heading were substituted by a "dummy row with an empty key column", the row height, the
//! selection and the keyboard movement would be the same as for a real row, which makes the list
//! hard to read. However, **only the drawing** of the headings is taken over by
//! [`DialogState::on_listview_custom_draw`] (because the theme's color sinks in dark mode; see that
//! item for the reason).
//!
//! ## Resizing
//!
//! The list exceeds 60 rows, so it can be enlarged with `WS_THICKFRAME`, and a single place,
//! [`layout`], covers both `WM_SIZE` and `WM_DPICHANGED`. The width of the action column is
//! recomputed each time as "client width − key column − margin", so whatever width is gained
//! horizontally goes straight to the description.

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
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{PWSTR, w};

use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::dialog_theme;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::keyboard::cheat_sheet::{self, ShortcutCategory};

// Control IDs
const ID_LISTVIEW: i32 = 101;
const ID_HINT: i32 = 102;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

const ALL_CONTROL_IDS: [i32; 3] = [ID_LISTVIEW, ID_HINT, ID_BTN_CLOSE];

// Layout constants (based on 96 DPI)
const DIALOG_CLIENT_WIDTH: i32 = 660;
const DIALOG_CLIENT_HEIGHT: i32 = 560;
/// Enlarging is free, but below this size the list becomes unreadable.
const MIN_CLIENT_WIDTH: i32 = 480;
const MIN_CLIENT_HEIGHT: i32 = 320;
const MARGIN: i32 = 12;
const HINT_HEIGHT: i32 = 18;
/// Between the hint line and the list / separator.
const HINT_GAP: i32 = 8;
const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
/// The padding above and below the buttons, from the separator.
const BUTTON_BAND_PAD: i32 = 12;
/// The width of the key column. The longest is `Ctrl+Shift+A to Ctrl+Shift+Z`.
const KEYS_COLUMN_WIDTH: i32 = 210;
/// The amount subtracted for the vertical scroll bar when working out the width of the action
/// column.
const SCROLLBAR_ALLOWANCE: i32 = 24;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// A NUL-terminated UTF-16 buffer. It must stay alive while it is handed to `LVITEMW` /
/// `LVGROUP`.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct DialogState {
    /// The content to display. Built only once, in `on_create`.
    sheet: Vec<ShortcutCategory>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    /// The current client height (px). `button_area_top` uses it to work out the position of the
    /// separator.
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

        // The list itself. It is a read-only table, so click-sorting on the column header
        // (`LVS_NOSORTHEADER`) is disabled — the category group view and sorting do not go
        // together, and the header would be pressable yet do nothing.
        let lv_style = WINDOW_STYLE(
            WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | LVS_REPORT
                | LVS_SINGLESEL
                | LVS_SHOWSELALWAYS
                | LVS_NOSORTHEADER,
        );
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(MARGIN, MARGIN, 100, 100) // layout() fills in the real size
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
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN, MARGIN, BUTTON_WIDTH, BUTTON_HEIGHT)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// Pours the columns, groups and rows into the list. The content is fixed at creation, so this
    /// happens only once.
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

        // Enable the group view, then stack the groups and rows.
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
                    Some(WPARAM(usize::MAX)), // append at the end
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

    /// The y of the separator (client coordinates). The top edge of the button band.
    fn separator_y(&self) -> i32 {
        self.client_height - s(BUTTON_BAND_PAD * 2 + BUTTON_HEIGHT, self.dpi)
    }

    /// Lays the children out again for the current client size. The route shared by `WM_SIZE` and
    /// `WM_DPICHANGED`.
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

        // The action column takes the whole remaining width. The key column is fixed, so whatever
        // is gained by enlarging goes straight to the description.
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

/// The left indent of a group heading (based on 96 DPI). A measured value, chosen to match the OS
/// default look.
const GROUP_HEADER_INDENT: i32 = 4;
/// The gap between the heading's text and the rule extending to its right.
const GROUP_HEADER_RULE_GAP: i32 = 8;

impl DialogState {
    /// Draws the group headings itself (#906).
    ///
    /// **Replacing `clrText` does not change the color.** Unlike rows (`LVCDI_ITEM`), the heading's
    /// color is taken from the theme's `LVP_GROUPHEADER`, and `NMLVCUSTOMDRAW::clrText` is ignored
    /// (measured: passing a color with `CDRF_NEWFONT` still gives `#272D79`). `LVM_SETTEXTCOLOR`
    /// works only on rows too. In dark mode this deep blue nearly sinks into the dark background
    /// (`#282828`), so the drawing is taken over entirely with `CDRF_SKIPDEFAULT`.
    ///
    /// **All three themes draw it themselves.** Replacing it only for dark would leave two looks to
    /// carry, and the heading is an element newly added by this Issue, so there is no existing
    /// appearance to protect under "keep light as it is" (#903). All colors are taken from
    /// [`DialogPalette`](dialog_theme::DialogPalette), so in high contrast the system colors go in
    /// as they are.
    ///
    /// Changing the theme class on the `dialog_theme` side is also an option, but that module also
    /// serves the lists of connection management, sync preview and batch rename, so the global
    /// look is not touched for this one screen.
    fn on_listview_custom_draw(&self, window: HWND, lparam: LPARAM) -> LRESULT {
        let nmcd = lparam.0 as *mut NMLVCUSTOMDRAW;
        if nmcd.is_null() {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        let (stage, item_type) = unsafe { ((*nmcd).nmcd.dwDrawStage, (*nmcd).dwItemType) };
        if stage != CDDS_PREPAINT {
            return LRESULT(CDRF_DODEFAULT as isize);
        }
        // **A group does not arrive at `CDDS_ITEMPREPAINT`.** Unlike the drawing of rows, a heading
        // arrives one at a time as `CDDS_PREPAINT` carrying `dwItemType = LVCDI_GROUP` (measured:
        // the list body's prepaint is `LVCDI_ITEMSLIST`, followed by `LVCDI_GROUP` for each group,
        // and rows are `CDDS_ITEMPREPAINT` + `LVCDI_ITEM`). Waiting at `CDDS_ITEMPREPAINT` never
        // gets it.
        if item_type != LVCDI_GROUP {
            // The list body's prepaint. Do not cut it off here; keep receiving the later
            // notifications.
            return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
        }
        let (hdc, group_id) = unsafe { ((*nmcd).nmcd.hdc, (*nmcd).nmcd.dwItemSpec) };
        let Some(title) = self.sheet.get(group_id).map(|c| c.title.as_str()) else {
            return LRESULT(CDRF_DODEFAULT as isize);
        };
        // **`nmcd.rc` is not the heading but the rectangle of the whole group** (measured: the
        // heading plus all the rows under it, 524px high). Painting it as is would wipe out the
        // background of the rows under it, and the text would be drawn at the center of the group,
        // i.e. behind the rows, out of sight. The rectangle of the heading alone is queried with
        // `LVM_GETGROUPRECT` and `LVGGR_HEADER`.
        let Some(header_rect) = self.group_header_rect(window, group_id) else {
            return LRESULT(CDRF_DODEFAULT as isize);
        };
        self.draw_group_header(window, hdc, header_rect, title);
        LRESULT(CDRF_SKIPDEFAULT as isize)
    }

    /// The rectangle of **only the heading row** of the group `group_id` (the list's client
    /// coordinates).
    fn group_header_rect(&self, window: HWND, group_id: usize) -> Option<RECT> {
        let lv = unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }.ok()?;
        // Pass LVGGR_* in `top` as the input (a convention specific to this API).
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

    /// Draws one heading. The text goes on the left, and a rule is drawn to its right (the same
    /// form as the OS default).
    fn draw_group_header(&self, window: HWND, hdc: HDC, rect: RECT, title: &str) {
        let palette = dialog_theme::palette_for(window);
        let mut text: Vec<u16> = title.encode_utf16().collect();
        unsafe {
            // The background is the same as the list's surface. `CDRF_SKIPDEFAULT` stops the
            // default drawing altogether, so paint it ourselves.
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

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        // `IsDialogMessageW` delivers `Esc` as `IDCANCEL` (= `ID_CANCEL`).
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
            // The drawing of the category headings (all three themes draw it themselves; see
            // `on_listview_custom_draw` for the reason).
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
                // The separator and the button band are drawn in WM_PAINT, so invalidate
                // explicitly so that an old line does not remain when shrinking.
                unsafe {
                    let _ = InvalidateRect(Some(window), None, true);
                }
                Some(LRESULT(0))
            }
            // Do not allow shrinking down to a size at which the list becomes unreadable.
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
            // The headings' own drawing selects the same font, so unless this is updated only the
            // headings are left behind with the old DPI's glyphs (out of step with the children
            // that were given `WM_SETFONT`).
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
        // Applying the suggested rectangle brings a WM_SIZE, but in case an implementation differs
        // and it does not arrive, re-read the height ourselves too.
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

/// The window style. The same value is used for the frame-inclusive size conversion of
/// `WM_GETMINMAXINFO` and for creation.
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

    /// Opens the shortcuts list (#906). It does not return until it is closed (modal).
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
        // It is modal, so it is not released at `WM_DESTROY` (ownership is here).
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}
