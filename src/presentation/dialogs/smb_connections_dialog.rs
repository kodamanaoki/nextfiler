use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_GETSELECTEDCOUNT,
    LVM_GETSELECTIONMARK, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::smb_connection_service::{SmbConnectionService, is_smb_auth_failure};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::smb_connect_dialog::{SmbConnectDialog, SmbConnectInitial};

// Control IDs
const ID_LISTVIEW: i32 = 101;
const ID_BTN_NEW: i32 = 102;
const ID_BTN_RECONNECT: i32 = 103;
const ID_BTN_REMOVE: i32 = 104;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// Layout constants (based on 96 DPI)
/// Wide enough for the button row: Remove is 196 for the fr caption (#3019, #3020).
const DIALOG_CLIENT_WIDTH: i32 = 648;
const MARGIN_H: i32 = 12; // The left and right margin (= matches MARGIN_RIGHT of dialog_helper)
const LISTVIEW_X: i32 = MARGIN_H; // 12
const LISTVIEW_Y: i32 = 12;
const LISTVIEW_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2; // 624
const LISTVIEW_HEIGHT: i32 = 190;
const LISTVIEW_COL_WIDTHS: [i32; 3] = [216, 216, 140]; // The width of each column (96 DPI)
const LISTVIEW_SEPARATOR_GAP: i32 = 12; // The margin between the list view bottom and the separator
const BUTTON_AREA_TOP_Y: i32 = LISTVIEW_Y + LISTVIEW_HEIGHT + LISTVIEW_SEPARATOR_GAP; // 214
const BUTTON_Y: i32 = BUTTON_AREA_TOP_Y + 12; // 226  (top padding inside the gray area)
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12; // 268
/// The widths of the New / Reconnect / Remove / Close buttons (96 DPI). The captions of en need 152
/// / 136 / 168 (#2988), and fr needs 196 for Remove (#3019, #3020); pinned by
/// `smb_connections_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 4] = [156, 140, 196, 96];

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

const ALL_CONTROL_IDS: [i32; 5] = [
    ID_LISTVIEW,
    ID_BTN_NEW,
    ID_BTN_RECONNECT,
    ID_BTN_REMOVE,
    ID_BTN_CLOSE,
];

struct DialogState {
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // Initialize CommonControls
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        // ListView
        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(LISTVIEW_X, LISTVIEW_Y, LISTVIEW_WIDTH, LISTVIEW_HEIGHT)
            .id(ID_LISTVIEW)
            .build()?;

        // ListView extended styles
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
            }
        }

        // Add the columns
        let col_defs: &[(&str, i32)] = &[
            (
                &crate::fl!("smb-connections-dialog-col-server"),
                s(LISTVIEW_COL_WIDTHS[0], dpi),
            ),
            (
                &crate::fl!("smb-connections-dialog-col-share"),
                s(LISTVIEW_COL_WIDTHS[1], dpi),
            ),
            (
                &crate::fl!("smb-connections-dialog-col-status"),
                s(LISTVIEW_COL_WIDTHS[2], dpi),
            ),
        ];
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (i, (text, width)) in col_defs.iter().enumerate() {
                    let mut text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        cx: *width,
                        pszText: windows::core::PWSTR(text_wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(i)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        // The buttons (right-aligned: in the order New / Reconnect / Remove / Close)
        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_labels = [
            (crate::fl!("smb-connections-dialog-btn-new"), ID_BTN_NEW),
            (
                crate::fl!("smb-connections-dialog-btn-reconnect"),
                ID_BTN_RECONNECT,
            ),
            (
                crate::fl!("smb-connections-dialog-btn-remove"),
                ID_BTN_REMOVE,
            ),
            (crate::fl!("common-close"), ID_BTN_CLOSE),
        ];
        for (index, ((label, ctrl_id), x)) in btn_labels.iter().zip(btn_xs.iter()).enumerate() {
            let width = s(BUTTON_WIDTHS[index], dpi);
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(*x, s(BUTTON_Y, dpi), width, s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // From the second one of the band on, place them in the same group so that arrow keys
            // move to the neighbor (#1697).
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        // Apply the font
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);

        Ok(())
    }

    /// Redraws the connection list in the ListView.
    fn refresh_list(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);

            let configs = SmbConnectionService::list();
            for (i, cfg) in configs.iter().enumerate() {
                let share = cfg.path.as_deref().unwrap_or_default();
                let status = if SmbConnectionService::is_connected(&cfg.host, share) {
                    crate::fl!("smb-connections-dialog-status-connected")
                } else {
                    crate::fl!("smb-connections-dialog-status-disconnected")
                };

                let mut server_wide: Vec<u16> =
                    cfg.host.encode_utf16().chain(std::iter::once(0)).collect();
                let mut item = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 0,
                    pszText: windows::core::PWSTR(server_wide.as_mut_ptr()),
                    cchTextMax: server_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_INSERTITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut item as *mut _ as isize)),
                );

                // The share column
                let mut share_wide: Vec<u16> =
                    share.encode_utf16().chain(std::iter::once(0)).collect();
                let mut sub1 = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 1,
                    pszText: windows::core::PWSTR(share_wide.as_mut_ptr()),
                    cchTextMax: share_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut sub1 as *mut _ as isize)),
                );

                // The status column
                let mut status_wide: Vec<u16> =
                    status.encode_utf16().chain(std::iter::once(0)).collect();
                let mut sub2 = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 2,
                    pszText: windows::core::PWSTR(status_wide.as_mut_ptr()),
                    cchTextMax: status_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut sub2 as *mut _ as isize)),
                );
            }
        }
        Self::update_button_states(window);
    }

    /// Enables or disables the buttons depending on whether a row is selected.
    fn update_button_states(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            let has_sel = sel_count > 0;

            for id in [ID_BTN_RECONNECT, ID_BTN_REMOVE] {
                if let Ok(btn) = GetDlgItem(Some(window), id) {
                    let _ = EnableWindow(btn, has_sel);
                }
            }
        }
    }

    /// Returns the index of the selected row.
    fn selected_index(window: HWND) -> Option<i32> {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return None;
            };
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            if sel_count == 0 {
                return None;
            }
            let sel = SendMessageW(lv, LVM_GETSELECTIONMARK, None, None).0;
            if sel < 0 { None } else { Some(sel as i32) }
        }
    }
}

impl DialogState {
    /// Opens the connection dialog and connects, and if it succeeds, saves and updates the list.
    /// If the failure can be fixed by the input ([`SmbConnectInitial::retry_after`]), reopens the
    /// dialog filled with the edited input and the username.
    fn prompt_and_connect(window: HWND, h_font: HFONT, mut initial: SmbConnectInitial) {
        use crate::infrastructure::smb_filesystem::SmbConnectionManager;
        loop {
            let Some(r) = SmbConnectDialog::show(window, h_font, &initial) else {
                return;
            };
            match SmbConnectionManager::connect(&r.server, &r.share, r.credential.as_ref()) {
                Ok(()) => {
                    if let Err(e) = SmbConnectionService::add(&r) {
                        log::error!("SmbConnectionService::add failed: {}", e);
                    }
                    Self::refresh_list(window);
                    return;
                }
                // This dialog has its own wndproc and holds no WindowState / dialog_service /
                // toast_manager, and it wraps an AppError in an operation-specific message such as
                // "Failed to connect: {…}" and shows it inside the modal loop. The generic
                // ErrorPresenter::post_notify is not applied, as a deliberate exception (#696).
                Err(e) => {
                    DialogHelper::show_error_message(
                        window,
                        &crate::fl!("smb-connections-dialog-title"),
                        &crate::fl!(
                            "smb-connect-dialog-error-connect-failed",
                            message =
                                crate::presentation::error_notification::ErrorPresenter::localize(
                                    &e
                                )
                        ),
                    );
                    // This is a failure of input sent from the dialog, so it reopens even for a
                    // wrong share name (67 / 1244) or the remainder of the previous failure (31)
                    // (#2503). This is separate from the branch for the failure of the [Reconnect]
                    // button itself.
                    match SmbConnectInitial::retry_after(&e, &r) {
                        Some(next) => initial = next,
                        None => return,
                    }
                }
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP_Y, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SmbConnectionsDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        Self::refresh_list(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_NEW => {
                Self::prompt_and_connect(window, self.h_font, SmbConnectInitial::default());
            }
            ID_BTN_RECONNECT => {
                if let Some(idx) = Self::selected_index(window) {
                    let configs = SmbConnectionService::list();
                    if let Some(cfg) = configs.get(idx as usize) {
                        let server = cfg.host.clone();
                        let share = cfg.path.clone().unwrap_or_default();
                        match SmbConnectionService::reconnect(&server, &share) {
                            Ok(()) => {
                                Self::refresh_list(window);
                            }
                            Err(e) => {
                                DialogHelper::show_error_message(
                                    window,
                                    &crate::fl!("smb-connections-dialog-title"),
                                    &crate::fl!(
                                        "smb-connections-dialog-error-reconnect-failed",
                                        message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                                    ),
                                );

                                // For an authentication failure, have the user enter it again
                                // in the connection dialog filled with the username. The
                                // wndproc of the list dialog does not hold &mut WindowState, so
                                // it may open the dialog directly, nested (the same as
                                // [New Connection...]). The post of #1940 takes the main window
                                // as the parent and even moves the pane, so it is unsuitable.
                                if is_smb_auth_failure(&e) {
                                    Self::prompt_and_connect(
                                        window,
                                        self.h_font,
                                        SmbConnectInitial::from_profile(
                                            cfg,
                                            SmbConnectionService::has_saved_credential(
                                                &server, &share,
                                            ),
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ID_BTN_REMOVE => {
                if let Some(idx) = Self::selected_index(window) {
                    let configs = SmbConnectionService::list();
                    if let Some(cfg) = configs.get(idx as usize) {
                        let server = cfg.host.clone();
                        let share = cfg.path.clone().unwrap_or_default();
                        if let Err(e) = SmbConnectionService::remove(&server, &share) {
                            DialogHelper::show_error_message(
                                window,
                                &crate::fl!("smb-connections-dialog-title"),
                                &crate::fl!(
                                    "smb-connections-dialog-error-remove-failed",
                                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                                ),
                            );
                        }
                        Self::refresh_list(window);
                    }
                }
            }
            ID_BTN_CLOSE => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // Move the window to the size and position recommended by Windows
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

        // Rearrange all child controls to fit the new DPI
        let dpi = new_dpi;
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetWindowPos(
                    lv,
                    None,
                    s(LISTVIEW_X, dpi),
                    s(LISTVIEW_Y, dpi),
                    s(LISTVIEW_WIDTH, dpi),
                    s(LISTVIEW_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                // Update the column widths to fit the new DPI
                for (i, &w) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(w, dpi) as isize)),
                    );
                }
            }

            let btn_xs = DialogHelper::right_aligned_button_xs(
                s(DIALOG_CLIENT_WIDTH, dpi),
                &BUTTON_WIDTHS,
                dpi,
            );
            let btn_ids = [ID_BTN_NEW, ID_BTN_RECONNECT, ID_BTN_REMOVE, ID_BTN_CLOSE];
            for (index, (ctrl_id, x)) in btn_ids.iter().zip(btn_xs.iter()).enumerate() {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        s(BUTTON_Y, dpi),
                        s(BUTTON_WIDTHS[index], dpi),
                        s(BUTTON_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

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

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_NOTIFY {
            Self::update_button_states(window);
        }
        None
    }
}

pub struct SmbConnectionsDialog;

impl SmbConnectionsDialog {
    /// Shows the management dialog modally.
    pub fn show(parent: HWND, h_font: HFONT) {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("smb-connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSmbConnectionsDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
            }
            Err(e) => {
                log::error!("SmbConnectionsDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::{
        assert_button_fits_in_every_catalog, assert_line_fits_in_every_catalog,
    };

    /// A DPI change lays the buttons out with their own widths as well (#2988). The message cannot
    /// be sent to the app from outside (`ERROR_MESSAGE_SYNC_ONLY`), so a real window is used here.
    #[test]
    fn a_dpi_change_keeps_the_width_of_each_button() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowRect,
        };

        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .expect("a window for the dialog's controls");
            DialogState::create_controls(window, HFONT::default(), 144).expect("the controls");
            let mut state = DialogState {
                h_font: HFONT::default(),
                owned_font: None,
                dpi: 144,
            };
            state.on_dpi_changed(window, 96, &RECT::default());

            let mut left = None;
            for (id, width) in [ID_BTN_NEW, ID_BTN_RECONNECT, ID_BTN_REMOVE, ID_BTN_CLOSE]
                .into_iter()
                .zip(BUTTON_WIDTHS)
            {
                let mut rect = RECT::default();
                GetWindowRect(GetDlgItem(Some(window), id).unwrap(), &mut rect).unwrap();
                assert_eq!(rect.right - rect.left, width, "button {id}");
                if let Some(previous_right) = left {
                    assert_eq!(rect.left - previous_right, 12, "the gap before button {id}");
                }
                left = Some(rect.right);
            }
            let _ = DestroyWindow(window);
            if let Some(font) = state.owned_font {
                let _ = DeleteObject(font.into());
            }
        }
    }

    /// Every caption fits the control that shows it, in every catalog (#2988): the three buttons
    /// that were cut off in en, and the three column headers (about 12 px of margin around the
    /// text).
    #[test]
    fn smb_connections_text_fits_every_catalog() {
        for (key, width) in [
            ("smb-connections-dialog-btn-new", BUTTON_WIDTHS[0]),
            ("smb-connections-dialog-btn-reconnect", BUTTON_WIDTHS[1]),
            ("smb-connections-dialog-btn-remove", BUTTON_WIDTHS[2]),
            ("common-close", BUTTON_WIDTHS[3]),
        ] {
            assert_button_fits_in_every_catalog(key, width);
        }
        for (key, width) in [
            ("smb-connections-dialog-col-server", LISTVIEW_COL_WIDTHS[0]),
            ("smb-connections-dialog-col-share", LISTVIEW_COL_WIDTHS[1]),
            ("smb-connections-dialog-col-status", LISTVIEW_COL_WIDTHS[2]),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
    }

    /// The button row stays inside the dialog without overlapping, at each DPI, and the column
    /// widths leave room for the frame and the vertical scroll bar (#2988).
    #[test]
    fn the_buttons_and_columns_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert!(
                xs[0] >= s(MARGIN_H, dpi),
                "{dpi} DPI: the row starts left of the margin"
            );
            for i in 0..3 {
                assert!(
                    xs[i] + s(BUTTON_WIDTHS[i], dpi) <= xs[i + 1],
                    "{dpi} DPI: buttons {i} and {} overlap",
                    i + 1
                );
            }
            assert!(
                xs[3] + s(BUTTON_WIDTHS[3], dpi) <= client,
                "{dpi} DPI: the last button sticks out"
            );
        }
        // The frame (2 px) and the vertical scroll bar (17 px).
        let total: i32 = LISTVIEW_COL_WIDTHS.iter().sum();
        assert!(
            total + 2 + 17 <= LISTVIEW_WIDTH,
            "the columns exceed the list"
        );
    }
}
