//! The connection management dialog (#1329).
//!
//! Lists the **saved connections** of SFTP / FTP / WebDAV / S3 / Seafile / MEGA and performs New,
//! Edit, Disconnect and Delete. SMB establishes an OS connection (WNet), so it has a separate
//! dialog ([`SmbConnectionsDialog`]); the cloud kinds have a different data model (bookmarks), so
//! [`CloudConnectionsDialog`] handles them.
//!
//! # Disconnect and delete
//!
//! - **Disconnect**: only closes the session and removes it from the cache. The saved connection
//!   remains, so the next navigation to that path reconnects automatically with the saved
//!   credentials.
//! - **Delete**: after disconnecting, also erases the connection settings, the saved credentials
//!   and the trust records of the host key / server certificate. Later navigation is guided to the
//!   connection dialog.
//!
//! A "Reconnect" button is **deliberately not provided**. Every connection file system connects
//! lazily, so pressing it would not actually connect and would not change the status display
//! (SMB's Reconnect has a real entity behind it, because WNet establishes the OS connection).
//!
//! [`SmbConnectionsDialog`]: crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog
//! [`CloudConnectionsDialog`]: crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_GETITEMCOUNT, LVM_GETSELECTEDCOUNT, LVM_GETSELECTIONMARK,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetClientRect, GetDlgItem, GetWindowRect, MF_STRING,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_TOPALIGN, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WM_SIZE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::w;

use crate::application::connection_manager_service::{
    ConnectionManagerService, ConnectionRow, endpoint_label, protocol_label,
};
use crate::domain::connection_profile::ConnectionProfile;
use crate::presentation::constants::id;
use crate::presentation::dialogs::connect_flow::{
    ConnectFlow, ConnectOutcome, ConnectionHolders, ConnectionKind,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_LISTVIEW: i32 = 101;
const ID_BTN_NEW: i32 = 102;
const ID_BTN_EDIT: i32 = 103;
const ID_BTN_DISCONNECT: i32 = 104;
const ID_BTN_FORGET: i32 = 105;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

/// The item ids of the "New" popup menu. `TrackPopupMenu` uses 0 for "no selection", so they are
/// numbered from 1.
const MENU_NEW_SFTP: usize = 1;
const MENU_NEW_FTP: usize = 2;
const MENU_NEW_WEBDAV: usize = 3;
const MENU_NEW_S3: usize = 4;
const MENU_NEW_SEAFILE: usize = 5;
const MENU_NEW_MEGA: usize = 6;

const DIALOG_CLIENT_WIDTH: i32 = 560;
const MARGIN_H: i32 = 12;
const LISTVIEW_X: i32 = MARGIN_H;
const LISTVIEW_Y: i32 = 12;
const LISTVIEW_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const LISTVIEW_HEIGHT: i32 = 220;
const LISTVIEW_COL_WIDTHS: [i32; 3] = [90, 300, 130];
const BUTTON_W: i32 = 96;
const BUTTON_H: i32 = 30;
/// The margin below the buttons.
const BUTTON_BOTTOM: i32 = 12;
/// The margin between the separator above the buttons and the buttons.
const BUTTON_TOP_MARGIN: i32 = 12;
/// The initial dialog height.
const DIALOG_CLIENT_HEIGHT: i32 =
    LISTVIEW_Y + LISTVIEW_HEIGHT + BUTTON_TOP_MARGIN + BUTTON_TOP_MARGIN + BUTTON_H + BUTTON_BOTTOM;

/// Five buttons are lined up right-aligned (New / Edit / Disconnect / Delete / Close).
const BUTTON_IDS: [i32; 5] = [
    ID_BTN_NEW,
    ID_BTN_EDIT,
    ID_BTN_DISCONNECT,
    ID_BTN_FORGET,
    ID_BTN_CLOSE,
];

/// The count passed to `calc_right_aligned_buttons` (derived from [`BUTTON_IDS`] so that it cannot
/// drift from the table in a second place).
const BUTTON_COUNT: i32 = BUTTON_IDS.len() as i32;

const ALL_CONTROL_IDS: [i32; 6] = [
    ID_LISTVIEW,
    ID_BTN_NEW,
    ID_BTN_EDIT,
    ID_BTN_DISCONNECT,
    ID_BTN_FORGET,
    ID_BTN_CLOSE,
];

/// Builds the three columns shown in one row of the list.
///
/// The status column is "whether the app holds the FS of this endpoint", not whether a socket is
/// open at this very moment (the definition of [`ConnectionRow::mounted`]).
fn row_columns(row: &ConnectionRow) -> [String; 3] {
    let status = if row.mounted {
        crate::fl!("connections-status-connected")
    } else {
        crate::fl!("connections-status-disconnected")
    };
    [
        protocol_label(&row.profile.scheme),
        endpoint_label(&row.profile),
        status,
    ]
}

/// Decides which row to select again after the list is rebuilt.
///
/// **The identity of the connection takes priority over the row number.**
/// [`ConnectionManagerService::rows`] re-sorts by protocol, host, port and user name, so when an
/// edit changes them the position of the target row moves. Selecting the old index as it is
/// **highlights a different connection, and a following disconnect or delete would operate on an
/// unintended connection**.
///
/// Only when `preferred_key` is not found in the list (it was deleted, or disappeared in an edit)
/// does it fall back to the row number and select the next row that moved up (the last row if it
/// was at the end).
fn restored_selection(
    previous_index: Option<usize>,
    preferred_key: Option<&str>,
    rows: &[ConnectionRow],
) -> Option<usize> {
    if let Some(key) = preferred_key
        && let Some(index) = rows
            .iter()
            .position(|row| row.profile.credential_key() == key)
    {
        return Some(index);
    }
    let previous_index = previous_index?;
    if rows.is_empty() {
        return None;
    }
    Some(previous_index.min(rows.len() - 1))
}

struct DialogState {
    holders: ConnectionHolders,
    /// The rows shown in the list. The row numbers of the ListView refer to this order.
    rows: Vec<ConnectionRow>,
    /// The connection to select again at the next redraw (`credential_key`). So that the same
    /// connection stays selected even when an edit changes the order, the side that performed the
    /// operation leaves "which one to select again" here as an identity.
    pending_selection: Option<String>,
    /// The destination when a new connection succeeded. Once it is `Some`, the dialog closes and
    /// the caller opens it.
    outcome: Option<ConnectOutcome>,
    /// Endpoints that were deleted and are **no longer usable**
    /// ([`ConnectionsDialogResult::invalidated`]).
    invalidated: Vec<ConnectionProfile>,
    /// Endpoints that were connected again ([`ConnectionsDialogResult::reconnected`]).
    reconnected: Vec<ConnectionProfile>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    client_w: i32,
    client_h: i32,
}

impl DialogState {
    /// Notes an endpoint that was released. Any entry for the same endpoint that was connected
    /// again earlier in the same dialog is withdrawn.
    ///
    /// For operations on the same connection, **the later one is the final state**. If "Edit →
    /// Disconnect" left the re-pointing in place, the re-pointing would silently reconnect from
    /// the saved settings and undo the disconnect (#2877).
    fn note_invalidated(&mut self, profile: ConnectionProfile) {
        self.reconnected.retain(|p| !p.same_endpoint(&profile));
        self.invalidated.push(profile);
    }

    /// Notes an endpoint that was connected again. Any entry for the same endpoint that was
    /// released earlier in the same dialog is withdrawn (the final state of "Disconnect → Edit" is
    /// connected; tabs are not set aside to Home but re-pointed to the new connection).
    ///
    /// The note of the same connection that was connected again earlier is also replaced. The
    /// displayed user of a tab is rewritten to the user in the note (#2886), so if the connection
    /// is edited twice as "alice → bob → carol" and bob remains, the tab shows bob while the real
    /// entity runs as carol.
    fn note_reconnected(&mut self, profile: ConnectionProfile) {
        self.withdraw_invalidated(&profile);
        self.reconnected.retain(|p| !p.same_endpoint(&profile));
        self.reconnected.push(profile);
    }

    /// Withdraws an endpoint that was released earlier in the same dialog (the later connection
    /// is the final state).
    fn withdraw_invalidated(&mut self, profile: &ConnectionProfile) {
        self.invalidated.retain(|p| !p.same_endpoint(profile));
    }

    /// Builds the use case that bundles the registries and performs the processing.
    ///
    /// The registries are `&dyn` borrows, so the service is created and discarded on every
    /// operation (holding it would need a self-referential lifetime in `DialogState`). Building it
    /// takes only one `Vec`.
    fn with_service<R>(&self, f: impl FnOnce(&ConnectionManagerService<'_>) -> R) -> R {
        let service = ConnectionManagerService::new(vec![
            self.holders.sftp.as_ref(),
            self.holders.ftp.as_ref(),
            self.holders.webdav.as_ref(),
            self.holders.s3.as_ref(),
            self.holders.seafile.as_ref(),
            self.holders.mega.as_ref(),
        ]);
        f(&service)
    }

    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(LISTVIEW_X, LISTVIEW_Y, LISTVIEW_WIDTH, LISTVIEW_HEIGHT)
            .id(ID_LISTVIEW)
            .build()?;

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

        let col_defs: &[(&str, i32)] = &[
            (
                &crate::fl!("connections-col-protocol"),
                s(LISTVIEW_COL_WIDTHS[0], dpi),
            ),
            (
                &crate::fl!("connections-col-endpoint"),
                s(LISTVIEW_COL_WIDTHS[1], dpi),
            ),
            (
                &crate::fl!("connections-col-status"),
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

        let btn_xs = DialogHelper::calc_right_aligned_buttons(
            s(DIALOG_CLIENT_WIDTH, dpi),
            BUTTON_COUNT,
            dpi,
        );
        let btn_labels = [
            crate::fl!("connections-btn-new"),
            crate::fl!("connections-btn-edit"),
            crate::fl!("connections-btn-disconnect"),
            crate::fl!("connections-btn-forget"),
            crate::fl!("common-close"),
        ];
        let btn_y = s(DIALOG_CLIENT_HEIGHT - BUTTON_BOTTOM - BUTTON_H, dpi);
        for (index, ((label, ctrl_id), x)) in btn_labels
            .iter()
            .zip(BUTTON_IDS.iter())
            .zip(btn_xs.iter())
            .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(*x, btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // From the second one of the band on, place them in the same group so that arrow keys
            // move to the neighbor (#1697).
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    /// Rearranges the controls when the window size changes.
    fn resize_controls(&self, window: HWND) {
        let dpi = self.dpi;
        let (client_w, client_h) = (self.client_w, self.client_h);
        if client_w == 0 || client_h == 0 {
            return;
        }
        let button_bar_h = s(BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN, dpi);
        let lv_h = (client_h - s(LISTVIEW_Y, dpi) - button_bar_h).max(s(20, dpi));
        let lv_w = client_w - s(MARGIN_H * 2, dpi);
        let btn_y = client_h - s(BUTTON_H + BUTTON_BOTTOM, dpi);

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetWindowPos(
                    lv,
                    None,
                    s(LISTVIEW_X, dpi),
                    s(LISTVIEW_Y, dpi),
                    lv_w,
                    lv_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let btn_xs = DialogHelper::calc_right_aligned_buttons(client_w, BUTTON_COUNT, dpi);
            for (ctrl_id, x) in BUTTON_IDS.iter().zip(btn_xs.iter()) {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        btn_y,
                        s(BUTTON_W, dpi),
                        s(BUTTON_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    /// Reloads the saved connections and redraws the ListView.
    ///
    /// `rows` is rebuilt every time the list is rebuilt, so the row numbers always match what is
    /// displayed.
    ///
    /// `LVM_DELETEALLITEMS` also drops the selection, so **the selected row is carried over across
    /// the rebuild**. Without that, the selection disappears after every single operation, Edit /
    /// Disconnect / Delete become disabled, and the next operation is impossible unless the row is
    /// selected again each time (confirmed on a real machine). When a deletion reduces the rows,
    /// the next row that moved up (the last row if it was at the end) is selected.
    fn refresh_list(&mut self, window: HWND) {
        let previous_index = Self::selected_row(window);
        let preferred_key = self.pending_selection.take();
        self.rows = self.with_service(|service| service.rows());
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);

            for (row_index, row) in self.rows.iter().enumerate() {
                for (col_index, text) in row_columns(row).iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row_index as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let message = if col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        message,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
        if let Some(row) = restored_selection(previous_index, preferred_key.as_deref(), &self.rows)
        {
            Self::select_item(window, row);
        }
        Self::update_button_states(window);
    }

    fn select_item(window: HWND, row: usize) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let count = SendMessageW(lv, LVM_GETITEMCOUNT, None, None).0;
            if count <= 0 || row >= count as usize {
                return;
            }
            let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            let mut item = LVITEMW {
                stateMask: flags,
                state: flags,
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    /// Enables or disables the buttons that need a selected row (Edit / Disconnect / Delete)
    /// depending on whether there is a selection.
    fn update_button_states(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let has_sel = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 > 0;
            for ctrl_id in [ID_BTN_EDIT, ID_BTN_DISCONNECT, ID_BTN_FORGET] {
                if let Ok(btn) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = EnableWindow(btn, has_sel);
                }
            }
        }
    }

    fn selected_row(window: HWND) -> Option<usize> {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return None;
            };
            if SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 == 0 {
                return None;
            }
            let sel = SendMessageW(lv, LVM_GETSELECTIONMARK, None, None).0;
            if sel < 0 { None } else { Some(sel as usize) }
        }
    }

    /// "New": lets the user choose a protocol and then runs the connection flow of that protocol.
    ///
    /// When the connection succeeds, the destination is noted in [`Self::outcome`] and the dialog
    /// closes (the caller navigates there). The input items of the connection dialog differ per
    /// protocol, so instead of one generic form the existing connection dialogs are used as they
    /// are.
    fn handle_new(&mut self, window: HWND) {
        let Some(kind) = Self::pick_protocol(window) else {
            return;
        };
        let outcome = ConnectFlow::connect(window, self.h_font, &self.holders, kind, None);
        if let Some(outcome) = outcome {
            // Even when an existing endpoint is newly connected with changed registration contents,
            // the holder replaces the old instance. The re-pointing is done by the caller that
            // receives `outcome` (`navigate_after_connect`), so it is not noted here, and what was
            // noted earlier (released, or reconnected by an edit) is also withdrawn — re-pointing
            // twice would make a search-result tab redo the search (#2877).
            self.withdraw_invalidated(&outcome.profile);
            self.reconnected
                .retain(|p| !p.same_endpoint(&outcome.profile));
            self.outcome = Some(outcome);
            DialogHelper::restore_parent_and_close(window);
        }
    }

    /// Shows the protocol-selection popup menu right below the "New" button.
    fn pick_protocol(window: HWND) -> Option<ConnectionKind> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let items = [
                (MENU_NEW_SFTP, crate::fl!("connections-new-sftp")),
                (MENU_NEW_FTP, crate::fl!("connections-new-ftp")),
                (MENU_NEW_WEBDAV, crate::fl!("connections-new-webdav")),
                (MENU_NEW_S3, crate::fl!("connections-new-s3")),
                (MENU_NEW_SEAFILE, crate::fl!("connections-new-seafile")),
                (MENU_NEW_MEGA, crate::fl!("connections-new-mega")),
            ];
            for (item_id, label) in &items {
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    *item_id,
                    windows::core::PCWSTR(wide.as_ptr()),
                );
            }

            // Show it at the lower left of the "New" button (screen coordinates). If the button
            // cannot be obtained, at the lower left of the dialog.
            let mut origin = POINT::default();
            let anchor = GetDlgItem(Some(window), ID_BTN_NEW).unwrap_or(window);
            let mut rect = RECT::default();
            if GetWindowRect(anchor, &mut rect).is_ok() {
                origin.x = rect.left;
                origin.y = rect.bottom;
            }

            let selected = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                origin.x,
                origin.y,
                None,
                window,
                None,
            );
            let _ = DestroyMenu(menu);

            match selected.0 as usize {
                MENU_NEW_SFTP => Some(ConnectionKind::Sftp),
                MENU_NEW_FTP => Some(ConnectionKind::Ftp),
                MENU_NEW_WEBDAV => Some(ConnectionKind::WebDav),
                MENU_NEW_S3 => Some(ConnectionKind::S3),
                MENU_NEW_SEAFILE => Some(ConnectionKind::Seafile),
                MENU_NEW_MEGA => Some(ConnectionKind::Mega),
                // 0 means "closed without choosing anything".
                _ => None,
            }
        }
    }

    /// "Edit": opens the connection dialog with the saved values as initial values and, once the
    /// connection can be established, saves it again.
    ///
    /// When the destination itself (scheme / host / port / access key ID) is changed,
    /// [`ConnectionManagerService::forget_replaced`] cleans up the old entry — because merely
    /// saving again would leave the old profile and the DPAPI file behind as orphans.
    fn handle_edit(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(kind) = ConnectionKind::from_scheme(&row.profile.scheme) else {
            // Only connection file systems appear in the list, so this normally does not happen (a
            // safeguard for when a scheme is added in the future).
            log::warn!(
                "ConnectionsDialog: no connect dialog for scheme {}",
                row.profile.scheme
            );
            return;
        };

        let Some(outcome) =
            ConnectFlow::connect(window, self.h_font, &self.holders, kind, Some(&row.profile))
        else {
            // If canceled, the selection stays as it is (the identity has not changed).
            self.pending_selection = Some(row.profile.credential_key());
            return;
        };

        // If the destination was changed, the row number after the redraw points to a different
        // connection. Note which one to select again as an identity.
        self.pending_selection = Some(outcome.profile.credential_key());

        // The side that disappears through replacement is, to an open pane, the same as a
        // "deleted connection".
        if !row.profile.same_endpoint(&outcome.profile) {
            self.note_invalidated(row.profile.clone());
        }
        // In an edit that changes the registration contents without changing the destination, the
        // holder retires the old instance and replaces it. Have the tabs that have that endpoint
        // open re-pointed to the new instance (#2877. If the registration contents are the same,
        // nothing was replaced and the re-pointing does nothing).
        self.note_reconnected(outcome.profile.clone());

        if let Err(e) = self.with_service(|service| service.forget_replaced(&row, &outcome.profile))
        {
            // The new connection has been saved, so all that is left is the cleanup of the old
            // entry. The old row would be left visible in the list, so show the error instead of
            // keeping quiet.
            DialogHelper::show_error_message(
                window,
                &crate::fl!("connections-dialog-title"),
                &crate::fl!(
                    "connections-error-forget-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                ),
            );
        }
    }

    /// "Disconnect": closes the session and removes it from the cache. The saved connection
    /// remains.
    fn handle_disconnect(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        // A disconnect does not change the identity, but if the row is selected again by identity
        // rather than by row number, the selection stays on the same connection even if another
        // session has rewritten the list.
        self.pending_selection = Some(row.profile.credential_key());
        self.with_service(|service| service.disconnect(&row));
        // Reflect the disconnect in the panes too. Merely removing it from the cache leaves the
        // pane that has the connection open using the FS it still holds — WebDAV / S3 keep the
        // HTTP client as well, so although the list says "Not connected", the pane can still
        // operate while actually connected.
        self.note_invalidated(row.profile.clone());
    }

    /// "Delete": after confirming what will be erased, erases the connection settings, the
    /// credentials and the TOFU records.
    fn handle_forget(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };

        // This operation cannot be undone, so list what will be erased and confirm.
        let confirmed = DialogHelper::confirm_yes_no(
            window,
            &crate::fl!("connections-forget-confirm-title"),
            &crate::fl!(
                "connections-forget-confirm-message",
                endpoint = format!(
                    "{} {}",
                    protocol_label(&row.profile.scheme),
                    endpoint_label(&row.profile)
                )
            ),
        );
        if !confirmed {
            return;
        }

        match self.with_service(|service| service.forget(&row)) {
            Ok(()) => self.note_invalidated(row.profile.clone()),
            Err(e) => DialogHelper::show_error_message(
                window,
                &crate::fl!("connections-dialog-title"),
                &crate::fl!(
                    "connections-error-forget-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                ),
            ),
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn button_area_top(&self) -> Option<i32> {
        if self.client_h == 0 {
            return None;
        }
        Some(self.client_h - s(BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("ConnectionsDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(window, &mut rect).is_ok() {
                self.client_w = rect.right - rect.left;
                self.client_h = rect.bottom - rect.top;
            }
        }
        self.resize_controls(window);
        self.refresh_list(window);
        Self::select_item(window, 0);
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetFocus(Some(lv));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_NEW => {
                self.handle_new(window);
                // If a new connection was established, the window is already closed (do not
                // redraw).
                if self.outcome.is_none() {
                    self.refresh_list(window);
                }
            }
            ID_BTN_EDIT => {
                self.handle_edit(window);
                self.refresh_list(window);
            }
            ID_BTN_DISCONNECT => {
                self.handle_disconnect(window);
                self.refresh_list(window);
            }
            ID_BTN_FORGET => {
                self.handle_forget(window);
                self.refresh_list(window);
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

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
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
            // WM_SIZE rearranges the controls, so only the column widths are updated here.
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (i, &width) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(width, new_dpi) as isize)),
                    );
                }
            }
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
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_NOTIFY {
            Self::update_button_states(window);
            return None;
        }
        if message == WM_SIZE {
            let new_w = (lparam.0 & 0xFFFF) as i32;
            let new_h = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if new_w > 0 && new_h > 0 {
                self.client_w = new_w;
                self.client_h = new_h;
                self.resize_controls(window);
                unsafe {
                    let _ = InvalidateRect(Some(window), None, true);
                }
            }
            return Some(LRESULT(0));
        }
        None
    }
}

/// The result of the connection management dialog.
#[derive(Default)]
pub struct ConnectionsDialogResult {
    /// The destination when a new connection was established (the caller navigates there).
    pub outcome: Option<ConnectOutcome>,
    /// Endpoints **released** in this dialog (old connections that were disconnected, deleted, or
    /// replaced by an edit).
    ///
    /// Removing them from the holder's cache **cannot invalidate the `Arc<dyn FileSystem>` that a
    /// pane already holds**. In particular, WebDAV / S3 keep the HTTP client alive along with the
    /// credentials, so after a disconnect the pane can still operate while showing "Not
    /// connected", and after a delete it can still communicate with the credentials that were
    /// supposed to be erased. The caller looks at this list and moves the corresponding panes away
    /// from that location on the spot.
    pub invalidated: Vec<ConnectionProfile>,
    /// Endpoints **connected again** by "Edit" in this dialog (#2877). The destination of "New" is
    /// not listed here, because the side that receives [`outcome`](Self::outcome) re-points it.
    ///
    /// When the same endpoint is connected again with changed registration contents (user name,
    /// credentials), the holder retires the old instance and replaces it with a new one (if the
    /// contents are the same it does not replace, and the re-pointing does nothing). A pane that
    /// has it open still holds the old `Arc`, so the caller looks at this list and re-points the
    /// corresponding tabs to the new instance, keeping the same location.
    /// It does not overlap with [`invalidated`](Self::invalidated) (for the same connection only
    /// the later operation remains).
    pub reconnected: Vec<ConnectionProfile>,
}

pub struct ConnectionsDialog;

impl ConnectionsDialog {
    /// Shows the connection management dialog modally.
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        holders: ConnectionHolders,
    ) -> ConnectionsDialogResult {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            holders,
            rows: Vec::new(),
            pending_selection: None,
            outcome: None,
            invalidated: Vec::new(),
            reconnected: Vec::new(),
            h_font,
            owned_font: None,
            dpi,
            client_w: 0,
            client_h: 0,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerConnectionsDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_THICKFRAME,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                // Take back here the ownership handed over with `Rc::into_raw` (the wndproc only
                // borrows).
                let state = unsafe { Rc::from_raw(state_ptr) };
                let mut state = state.borrow_mut();
                ConnectionsDialogResult {
                    outcome: state.outcome.take(),
                    invalidated: std::mem::take(&mut state.invalidated),
                    reconnected: std::mem::take(&mut state.reconnected),
                }
            }
            Err(e) => {
                log::error!("ConnectionsDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                ConnectionsDialogResult::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection_profile::ConnectionProfile;
    use crate::domain::connection_registry::ConnectionRegistry;
    use crate::domain::error::AppError;

    /// A registry that only builds the list rows (checks `row_columns` without real data).
    struct StubRegistry {
        profiles: Vec<ConnectionProfile>,
        mounted: bool,
    }

    impl ConnectionRegistry for StubRegistry {
        fn list(&self) -> Vec<ConnectionProfile> {
            self.profiles.clone()
        }
        fn is_mounted(&self, _profile: &ConnectionProfile) -> bool {
            self.mounted
        }
        fn disconnect(&self, _profile: &ConnectionProfile) {}
        fn forget(&self, _profile: &ConnectionProfile) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn profile(scheme: &str, host: &str, port: u16, user: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: Some(user.to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn columns_for(scheme: &str, mounted: bool) -> [String; 3] {
        let registry = StubRegistry {
            profiles: vec![profile(scheme, "host.example", 2222, "alice")],
            mounted,
        };
        let service = ConnectionManagerService::new(vec![&registry]);
        row_columns(&service.rows()[0])
    }

    #[test]
    fn test_row_columns_show_protocol_endpoint_and_status() {
        crate::tests::i18n::init_i18n();
        let cols = columns_for("sftp", true);
        assert_eq!(cols[0], "SFTP");
        assert_eq!(cols[1], "alice@host.example:2222");
        assert_eq!(cols[2], crate::fl!("connections-status-connected"));
    }

    #[test]
    fn test_row_columns_status_follows_mounted() {
        crate::tests::i18n::init_i18n();
        // The status column is "whether the app holds the FS". Mixing it up would show a
        // disconnected one as connected.
        let connected = columns_for("sftp", true);
        let disconnected = columns_for("sftp", false);
        assert_ne!(
            connected[2], disconnected[2],
            "different wording must appear for connected and not connected"
        );
        assert_eq!(
            disconnected[2],
            crate::fl!("connections-status-disconnected")
        );
    }

    #[test]
    fn test_button_layout_covers_every_button() {
        // Creation, rearrangement and font application read the same table (structurally
        // preventing a forgotten entry when a button is added).
        for id in BUTTON_IDS {
            assert!(
                ALL_CONTROL_IDS.contains(&id),
                "button {id} is missing from ALL_CONTROL_IDS (a DPI change leaves its font behind)"
            );
        }
        assert!(ALL_CONTROL_IDS.contains(&ID_LISTVIEW));
        assert_eq!(ALL_CONTROL_IDS.len(), BUTTON_IDS.len() + 1);
    }

    #[test]
    fn test_listview_fits_above_the_button_bar() {
        // The breakdown of the initial height must not be broken (the button band and the list do
        // not overlap).
        let button_bar_top = DIALOG_CLIENT_HEIGHT - (BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN);
        assert!(
            LISTVIEW_Y + LISTVIEW_HEIGHT <= button_bar_top,
            "the bottom of the list {} is past the top of the button band {}",
            LISTVIEW_Y + LISTVIEW_HEIGHT,
            button_bar_top
        );
        let total_col_width: i32 = LISTVIEW_COL_WIDTHS.iter().sum();
        assert!(
            total_col_width <= LISTVIEW_WIDTH,
            "the total column width {total_col_width} exceeds the list width {LISTVIEW_WIDTH}"
        );
    }

    #[test]
    fn test_buttons_fit_in_the_initial_width() {
        // There are five buttons (one more than in the existing dialogs). The left edge of the
        // right-aligned row must not become negative.
        let xs = DialogHelper::calc_right_aligned_buttons(DIALOG_CLIENT_WIDTH, BUTTON_COUNT, 96);
        assert_eq!(xs.len(), BUTTON_IDS.len());
        assert!(
            xs[0] >= MARGIN_H,
            "the leftmost button sticks out of the left margin {MARGIN_H}: x={}",
            xs[0]
        );
    }

    /// Builds three rows in the same order as `rows()` (protocol → host).
    fn sample_rows() -> Vec<ConnectionRow> {
        let registry = StubRegistry {
            profiles: vec![
                profile("sftp", "a.example", 22, "u"),
                profile("sftp", "b.example", 22, "u"),
                profile("sftp", "c.example", 22, "u"),
            ],
            mounted: false,
        };
        ConnectionManagerService::new(vec![&registry]).rows()
    }

    #[test]
    fn test_restored_selection_keeps_the_row_across_a_refresh() {
        // If the selection disappears after every operation, Edit / Disconnect / Delete become
        // disabled each time (hit on a real machine).
        let rows = sample_rows();
        assert_eq!(restored_selection(Some(1), None, &rows), Some(1));
        assert_eq!(restored_selection(Some(0), None, &rows), Some(0));
    }

    #[test]
    fn test_restored_selection_clamps_after_a_delete() {
        // After deleting the last row, select the last row rather than the row number that is gone.
        let rows = sample_rows();
        assert_eq!(restored_selection(Some(3), None, &rows), Some(2));
        // With no selection, nothing is selected again. Once the list is empty, nothing can be
        // selected.
        assert_eq!(restored_selection(None, None, &rows), None);
        assert_eq!(restored_selection(Some(0), None, &[]), None);
    }

    #[test]
    fn test_restored_selection_follows_the_identity_when_the_row_moved() {
        // Changing the host in an edit moves the sort order. Keeping the row number would select a
        // **different connection**, and a following disconnect or delete would operate on an
        // unintended connection.
        let rows = sample_rows();
        let moved = rows[2].profile.credential_key(); // c.example (row 0 was supposedly edited)
        assert_eq!(
            restored_selection(Some(0), Some(&moved), &rows),
            Some(2),
            "the identity must take priority over the row number"
        );
    }

    #[test]
    fn test_restored_selection_falls_back_when_the_identity_is_gone() {
        // If the specified connection has disappeared from the list (it was deleted, or another
        // session removed it), fall back to the row number.
        let rows = sample_rows();
        assert_eq!(
            restored_selection(Some(1), Some("sftp_gone_example_p22"), &rows),
            Some(1)
        );
        assert_eq!(
            restored_selection(Some(9), Some("sftp_gone_example_p22"), &rows),
            Some(2),
            "fall back to the row number, then clamp to the end"
        );
    }

    #[test]
    fn test_popup_menu_ids_are_distinct_and_nonzero() {
        // `TrackPopupMenu` uses 0 for "no selection". Assigning 0 could not be told apart from a
        // cancel.
        let ids = [
            MENU_NEW_SFTP,
            MENU_NEW_FTP,
            MENU_NEW_WEBDAV,
            MENU_NEW_S3,
            MENU_NEW_SEAFILE,
            MENU_NEW_MEGA,
        ];
        assert!(ids.iter().all(|id| *id != 0));
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
    }

    fn dialog_state() -> DialogState {
        DialogState {
            holders: ConnectionHolders {
                sftp: crate::infrastructure::sftp_filesystem::SftpConnections::for_test(),
                ftp: crate::infrastructure::ftp_filesystem::FtpConnections::for_test(),
                webdav: crate::infrastructure::webdav_filesystem::WebDavConnections::for_test(),
                s3: crate::infrastructure::s3_filesystem::S3Connections::for_test(),
                seafile: crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
                mega: crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            },
            rows: Vec::new(),
            pending_selection: None,
            outcome: None,
            invalidated: Vec::new(),
            reconnected: Vec::new(),
            h_font: HFONT::default(),
            owned_font: None,
            dpi: 96,
            client_w: 0,
            client_h: 0,
        }
    }

    /// **For operations on the same connection, only the later one remains** (#2877).
    ///
    /// If the re-pointing remained after "Edit → Disconnect", the caller's re-pointing would
    /// silently reconnect from the saved settings and undo the disconnect. If the set-aside entry
    /// remained after "Disconnect → Edit", the tab would be sent to Home even though the
    /// connection was made again. Different connections do not withdraw each other.
    #[test]
    fn the_later_operation_on_the_same_endpoint_wins() {
        let nas = profile("sftp", "nas.local", 22, "alice");
        let nas_as_bob = profile("sftp", "nas.local", 22, "bob");
        let other = profile("sftp", "other.local", 22, "alice");

        let mut edited_then_disconnected = dialog_state();
        edited_then_disconnected.note_reconnected(other.clone());
        edited_then_disconnected.note_reconnected(nas.clone());
        edited_then_disconnected.note_invalidated(nas_as_bob.clone());
        assert_eq!(edited_then_disconnected.reconnected, vec![other.clone()]);
        assert_eq!(
            edited_then_disconnected.invalidated,
            vec![nas_as_bob.clone()]
        );

        let mut disconnected_then_edited = dialog_state();
        disconnected_then_edited.note_invalidated(other.clone());
        disconnected_then_edited.note_invalidated(nas.clone());
        disconnected_then_edited.note_reconnected(nas_as_bob.clone());
        assert_eq!(disconnected_then_edited.invalidated, vec![other]);
        assert_eq!(disconnected_then_edited.reconnected, vec![nas_as_bob]);
    }

    /// **If the same connection is edited twice, only the later note remains** (#2886). The
    /// displayed user of a tab is rewritten to the user in the note, so if the earlier note
    /// remained, a user different from the real entity would be displayed.
    #[test]
    fn editing_the_same_endpoint_twice_keeps_only_the_later_user() {
        let nas_as_bob = profile("sftp", "nas.local", 22, "bob");
        let nas_as_carol = profile("sftp", "nas.local", 22, "carol");
        let other = profile("sftp", "other.local", 22, "alice");

        let mut state = dialog_state();
        state.note_reconnected(other.clone());
        state.note_reconnected(nas_as_bob);
        state.note_reconnected(nas_as_carol.clone());

        assert_eq!(state.reconnected, vec![other, nas_as_carol]);
    }
}
