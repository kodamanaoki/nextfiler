use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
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
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WM_SIZE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::w;

use crate::application::registered_folder_manager::{BookmarkEdit, RegisteredFolderManager};
use crate::domain::config::RegisteredFolder;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::constants::id;
use crate::presentation::dialogs::cloud_connection_edit_dialog::{
    CloudConnectionEditDialog, UrlValidator,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_LISTVIEW: i32 = 101;
const ID_BTN_ADD: i32 = 102;
const ID_BTN_EDIT: i32 = 103;
const ID_BTN_DELETE: i32 = 104;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

const DIALOG_CLIENT_WIDTH: i32 = 520;
const MARGIN_H: i32 = 12;
const LISTVIEW_X: i32 = MARGIN_H;
const LISTVIEW_Y: i32 = 12;
const LISTVIEW_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const LISTVIEW_HEIGHT: i32 = 200;
const LISTVIEW_COL_WIDTHS: [i32; 3] = [100, 140, 220];
const BUTTON_H: i32 = 30;
/// The margin below the buttons
const BUTTON_BOTTOM: i32 = 12;
/// The margin between the separator above the buttons and the buttons
const BUTTON_TOP_MARGIN: i32 = 12;
/// The initial dialog height
const DIALOG_CLIENT_HEIGHT: i32 =
    LISTVIEW_Y + LISTVIEW_HEIGHT + BUTTON_TOP_MARGIN + BUTTON_TOP_MARGIN + BUTTON_H + BUTTON_BOTTOM;

const ALL_CONTROL_IDS: [i32; 5] = [
    ID_LISTVIEW,
    ID_BTN_ADD,
    ID_BTN_EDIT,
    ID_BTN_DELETE,
    ID_BTN_CLOSE,
];

fn is_cloud_path(path: &str) -> bool {
    // "Is it a cloud" uses the single definition of VirtualPath (#777). Enumerating the variants
    // individually misses Dropbox/Box (it used to be limited to 3 variants, and service_name fell
    // to "other").
    VirtualPath::from_string(path).is_cloud()
}

fn service_name(path: &str) -> String {
    // The service display name is looked up from the single source of the unified scheme registry
    // (`display_name`) (#779). The per-variant match is abolished, and adding a service
    // propagates through one definition in the registry. A non-cloud one is `_other` (it is
    // effectively a fallback, because `cloud_entries` has already filtered by is_cloud).
    VirtualPath::from_string(path)
        .service_type()
        .and_then(crate::application::navigator::service_display_label)
        .unwrap_or_else(|| crate::fl!("cloud-connections-service-other"))
}

/// Why the Add / Edit form rejects a URL (#2948).
#[derive(Debug, PartialEq)]
enum UrlRejection {
    /// Not a cloud location.
    NotCloud,
    /// Already another bookmark.
    Duplicate,
}

impl UrlRejection {
    fn message(&self) -> String {
        match self {
            Self::NotCloud => crate::fl!("cloud-connection-edit-error-invalid-url"),
            Self::Duplicate => crate::fl!("cloud-connection-edit-error-duplicate"),
        }
    }
}

/// Checks the URL typed into the Add / Edit form against the bookmark paths `taken` and returns
/// the path to store, normally the canonical URL. `editing_from` is the stored path of the row
/// being edited.
///
/// Locations are compared as `VirtualPath`s, not as strings: a stored path is not always in the
/// canonical form (`box://0` is stored as typed, while its canonical URL is `box://0:Box`), so a
/// string comparison let the same place be added twice. The row being edited may keep its own
/// location, and when the input differs from its stored path only in spelling (the same canonical
/// URL) the stored path is returned unchanged, so that confirming it does not rewrite the path
/// (#2948). Equality ignores the display names of an ID-based path, but the canonical URL keeps
/// them, so an Edit that renames a segment of a `gdrive://{id}:{name}` path is still stored.
///
/// The Path / URL column shows the stored path as it is, so whatever the list shows is accepted
/// back here — it used to show a Google Drive row as a web URL, which this rejected (#2948).
fn check_connection_url(
    taken: &[String],
    url: &str,
    editing_from: Option<&str>,
) -> Result<String, UrlRejection> {
    let vpath = VirtualPath::from_string(url);
    if !vpath.is_cloud() {
        return Err(UrlRejection::NotCloud);
    }
    let canonical = vpath.to_canonical_url();
    if let Some(from) = editing_from
        && VirtualPath::from_string(from).to_canonical_url() == canonical
    {
        return Ok(from.to_string());
    }
    if taken
        .iter()
        .filter(|t| Some(t.as_str()) != editing_from)
        .any(|t| VirtualPath::from_string(t) == vpath)
    {
        return Err(UrlRejection::Duplicate);
    }
    Ok(canonical)
}

/// If a label is set, it takes priority. For Google Drive, the name is extracted from the id:name
/// form.
fn cloud_display_name(folder: &RegisteredFolder) -> String {
    if let Some(label) = &folder.label {
        return label.clone();
    }
    if let VirtualPath::GoogleDrive { segments } = VirtualPath::from_string(&folder.path)
        && let Some((_, name)) = segments.last()
        && !name.is_empty()
    {
        return name.clone();
    }
    folder.display_label()
}

/// Extracts only the cloud entries from working_folders and returns pairs of (working_index,
/// folder).
fn cloud_entries(folders: &[RegisteredFolder]) -> Vec<(usize, RegisteredFolder)> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| is_cloud_path(&f.path))
        .map(|(i, f)| (i, f.clone()))
        .collect()
}

/// Appends `path` to the copy and records the edit. `false` (nothing recorded) when `path` is
/// already a bookmark.
fn record_add(
    working: &mut Vec<RegisteredFolder>,
    edits: &mut Vec<BookmarkEdit>,
    path: String,
    label: Option<String>,
) -> bool {
    if working.iter().any(|f| f.path == path) {
        return false;
    }
    let mut folder = RegisteredFolder::new(path.clone());
    folder.label = label.clone();
    working.push(folder);
    edits.push(BookmarkEdit::Add { path, label });
    true
}

/// Replaces `path` and `label` of row `index` of the copy and records the edit, keyed by the row's
/// old path. `false` when the new path is already another bookmark.
///
/// An edit that changes neither is accepted but not recorded: replayed on close it would put the
/// label the dialog showed back over one changed elsewhere in the meantime (#2948).
fn record_update(
    working: &mut [RegisteredFolder],
    edits: &mut Vec<BookmarkEdit>,
    index: usize,
    path: String,
    label: Option<String>,
) -> bool {
    let from = working[index].path.clone();
    if path != from && working.iter().any(|f| f.path == path) {
        return false;
    }
    if path == from && label == working[index].label {
        return true;
    }
    working[index].path = path.clone();
    working[index].label = label.clone();
    edits.push(BookmarkEdit::Update { from, path, label });
    true
}

/// Removes row `index` of the copy and records the edit.
fn record_remove(working: &mut Vec<RegisteredFolder>, edits: &mut Vec<BookmarkEdit>, index: usize) {
    let removed = working.remove(index);
    edits.push(BookmarkEdit::Remove { path: removed.path });
}

struct DialogState {
    /// The copy shown in the list. Every change to it goes through `record_*`, which also appends
    /// to `edits`.
    working_folders: Vec<RegisteredFolder>,
    /// The accepted edits, applied to the current list when the dialog closes (#2947).
    edits: Vec<BookmarkEdit>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    client_w: i32,
    client_h: i32,
}

impl DialogState {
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
                &crate::fl!("cloud-connections-col-service"),
                s(LISTVIEW_COL_WIDTHS[0], dpi),
            ),
            (
                &crate::fl!("cloud-connections-col-label"),
                s(LISTVIEW_COL_WIDTHS[1], dpi),
            ),
            (
                &crate::fl!("cloud-connections-col-path"),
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

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 4, dpi);
        let btn_labels = [
            (crate::fl!("cloud-connections-btn-add"), ID_BTN_ADD),
            (crate::fl!("cloud-connections-btn-edit"), ID_BTN_EDIT),
            (crate::fl!("cloud-connections-btn-delete"), ID_BTN_DELETE),
            (crate::fl!("common-close"), ID_BTN_CLOSE),
        ];
        let btn_y = s(DIALOG_CLIENT_HEIGHT - BUTTON_BOTTOM - BUTTON_H, dpi);
        for (index, ((label, ctrl_id), x)) in btn_labels.iter().zip(btn_xs.iter()).enumerate() {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(*x, btn_y, s(96, dpi), s(BUTTON_H, dpi))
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
        let client_w = self.client_w;
        let client_h = self.client_h;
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
            let btn_xs = DialogHelper::calc_right_aligned_buttons(client_w, 4, dpi);
            let btn_ids = [ID_BTN_ADD, ID_BTN_EDIT, ID_BTN_DELETE, ID_BTN_CLOSE];
            for (ctrl_id, x) in btn_ids.iter().zip(btn_xs.iter()) {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        btn_y,
                        s(96, dpi),
                        s(BUTTON_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn refresh_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);

            let entries = cloud_entries(&self.working_folders);
            for (row, (_, folder)) in entries.iter().enumerate() {
                let svc = service_name(&folder.path);
                let label = cloud_display_name(folder);
                let cols = [svc, label, folder.path.clone()];
                for (col_idx, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    if col_idx == 0 {
                        let mut item = LVITEMW {
                            mask: LVIF_TEXT,
                            iItem: row as i32,
                            iSubItem: 0,
                            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                            cchTextMax: wide.len() as i32,
                            ..Default::default()
                        };
                        SendMessageW(
                            lv,
                            LVM_INSERTITEMW,
                            Some(WPARAM(0)),
                            Some(LPARAM(&mut item as *mut _ as isize)),
                        );
                    } else {
                        let mut sub = LVITEMW {
                            mask: LVIF_TEXT,
                            iItem: row as i32,
                            iSubItem: col_idx as i32,
                            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                            cchTextMax: wide.len() as i32,
                            ..Default::default()
                        };
                        SendMessageW(
                            lv,
                            LVM_SETITEMW,
                            Some(WPARAM(0)),
                            Some(LPARAM(&mut sub as *mut _ as isize)),
                        );
                    }
                }
            }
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

    fn update_button_states(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            let has_sel = sel_count > 0;
            for ctrl_id in [ID_BTN_EDIT, ID_BTN_DELETE] {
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
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            if sel_count == 0 {
                return None;
            }
            let sel = SendMessageW(lv, LVM_GETSELECTIONMARK, None, None).0;
            if sel < 0 { None } else { Some(sel as usize) }
        }
    }

    /// The form's check of a typed URL (#2948). It takes a snapshot of the paths, so the copy is
    /// not borrowed while the form runs its modal loop; nothing changes the copy meanwhile.
    fn url_validator(&self, editing_from: Option<String>) -> UrlValidator {
        let taken: Vec<String> = self
            .working_folders
            .iter()
            .map(|f| f.path.clone())
            .collect();
        Box::new(move |url| {
            check_connection_url(&taken, url, editing_from.as_deref())
                .map_err(|rejection| rejection.message())
        })
    }

    fn handle_add(&mut self, window: HWND) {
        let validate = self.url_validator(None);
        if let Some((new_path, new_label)) =
            CloudConnectionEditDialog::show(window, self.h_font, None, None, validate)
        {
            record_add(
                &mut self.working_folders,
                &mut self.edits,
                new_path,
                new_label,
            );
        }
    }

    fn handle_edit(&mut self, window: HWND) {
        let Some(sel_row) = Self::selected_row(window) else {
            return;
        };
        let entries = cloud_entries(&self.working_folders);
        let Some((working_idx, ref folder)) = entries.get(sel_row).cloned() else {
            return;
        };
        let initial_label = folder.label.as_deref().unwrap_or("");
        let validate = self.url_validator(Some(folder.path.clone()));
        if let Some((new_path, new_label)) = CloudConnectionEditDialog::show(
            window,
            self.h_font,
            Some(&folder.path),
            Some(initial_label),
            validate,
        ) {
            record_update(
                &mut self.working_folders,
                &mut self.edits,
                working_idx,
                new_path,
                new_label,
            );
        }
    }

    fn handle_delete(&mut self, window: HWND) {
        let Some(sel_row) = Self::selected_row(window) else {
            return;
        };
        let entries = cloud_entries(&self.working_folders);
        if let Some((working_idx, _)) = entries.get(sel_row) {
            record_remove(&mut self.working_folders, &mut self.edits, *working_idx);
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
            log::error!("CloudConnectionsDialog: failed to create controls: {}", e);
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
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(lv));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_ADD => {
                self.handle_add(window);
                self.refresh_list(window);
            }
            ID_BTN_EDIT => {
                self.handle_edit(window);
                self.refresh_list(window);
            }
            ID_BTN_DELETE => {
                self.handle_delete(window);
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
            // WM_SIZE rearranges the controls, so only the column widths are updated here
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (i, &w) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(w, new_dpi) as isize)),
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

pub struct CloudConnectionsDialog;

impl CloudConnectionsDialog {
    /// Shows the management dialog for cloud storage destinations modally.
    /// When it closes, the accepted Add / Edit / Delete operations are applied to the manager's
    /// current list with `manager.apply_edits()` — not by replacing the list with the copy, which
    /// would undo bookmark changes made elsewhere while the dialog was open (#2947). Returns
    /// whether that changed the list; operations that cancel out, or that were all skipped
    /// because the list changed elsewhere, return `false`.
    pub fn show(parent: HWND, h_font: HFONT, manager: &RegisteredFolderManager) -> bool {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let working_folders = manager.get();
        let state = Rc::new(RefCell::new(DialogState {
            working_folders,
            edits: Vec::new(),
            h_font,
            owned_font: None,
            dpi,
            client_w: 0,
            client_h: 0,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("cloud-connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerCloudConnectionsDialog"),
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
                let state = unsafe { Rc::from_raw(state_ptr) };
                let st = state.borrow();
                manager.apply_edits(&st.edits)
            }
            Err(e) => {
                log::error!("CloudConnectionsDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        UrlRejection, check_connection_url, cloud_entries, is_cloud_path, record_add,
        record_remove, record_update, service_name,
    };
    use crate::application::registered_folder_manager::RegisteredFolderManager;
    use crate::domain::config::RegisteredFolder;
    use crate::domain::virtual_path::VirtualPath;

    /// What is not a cloud location is rejected in the form, for Add and Edit alike (#2948).
    #[test]
    fn check_connection_url_rejects_non_cloud() {
        for url in [r"C:\x", "sftp://host/dir", "https://example.com/x"] {
            assert_eq!(
                check_connection_url(&[], url, None),
                Err(UrlRejection::NotCloud),
                "{url}"
            );
            assert_eq!(
                check_connection_url(&[], url, Some("box://0")),
                Err(UrlRejection::NotCloud),
                "{url}"
            );
        }
    }

    /// A location that is already another bookmark is rejected on Add and on Edit, while an Edit
    /// may keep its own location (#2948). Locations are compared, not spellings: `box://0` is
    /// stored as typed, while its canonical URL is `box://0:Box`.
    #[test]
    fn check_connection_url_rejects_duplicate_on_add_and_edit() {
        let gdrive = VirtualPath::from_string("gdrive://root").to_canonical_url();
        let taken = vec!["box://0".to_string(), gdrive.clone()];
        assert_ne!(
            VirtualPath::from_string("box://0").to_canonical_url(),
            "box://0"
        );
        for url in ["box://0", "box://0:Box", "gdrive://root", &gdrive] {
            assert_eq!(
                check_connection_url(&taken, url, None),
                Err(UrlRejection::Duplicate),
                "{url}"
            );
        }
        assert_eq!(
            check_connection_url(&taken, "box://0", Some(&gdrive)),
            Err(UrlRejection::Duplicate)
        );
        // An Edit that still points at its own row keeps the stored spelling, so confirming it
        // unchanged is not a change.
        for url in ["box://0", "box://0:Box"] {
            assert_eq!(
                check_connection_url(&taken, url, Some("box://0")),
                Ok("box://0".to_string()),
                "{url}"
            );
        }
        // Renaming a segment of its own path is an edit, not a respelling: the new name is
        // stored, although the location (the ID chain) is the same.
        let old = "gdrive://root:Google%20Drive/1AbC:Old";
        let renamed = "gdrive://root:Google%20Drive/1AbC:New";
        let taken = vec!["box://0".to_string(), old.to_string()];
        assert_eq!(
            check_connection_url(&taken, renamed, Some(old)),
            Ok(VirtualPath::from_string(renamed).to_canonical_url())
        );
        assert_eq!(
            check_connection_url(&taken, old, Some(old)),
            Ok(old.to_string())
        );
        assert_eq!(
            check_connection_url(&taken, "pcloud://d0", None),
            Ok(VirtualPath::from_string("pcloud://d0").to_canonical_url())
        );
    }

    /// The Path / URL column shows the stored path, so the text of every row is accepted back by
    /// the form as that same row (#2948: a Google Drive row used to show a web URL the form
    /// rejected).
    #[test]
    fn listed_path_is_accepted_back_as_the_same_row() {
        let folders: Vec<RegisteredFolder> = [
            "gdrive://root",
            "gdrive://root:Google%20Drive/1AbC:%E5%B9%B4%E6%AC%A1",
            "box://0",
            "pcloud://d0",
            "https://www.dropbox.com/home/Work",
        ]
        .into_iter()
        // Stored as typed, not canonicalized: older bookmarks are in either form.
        .map(|p| RegisteredFolder::new(p.into()))
        .collect();
        let taken: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
        for (_, folder) in cloud_entries(&folders) {
            assert_eq!(
                check_connection_url(&taken, &folder.path, Some(&folder.path)),
                Ok(folder.path.clone()),
                "{}",
                folder.path
            );
        }
    }

    /// An Edit confirmed without a change records nothing, so closing does not write the label
    /// the dialog showed over one changed elsewhere meanwhile (#2948).
    #[test]
    fn record_update_skips_unchanged() {
        let mut folder = RegisteredFolder::new("box://0".into());
        folder.label = Some("old".into());
        let mut working = vec![folder];
        let mut edits = Vec::new();
        assert!(record_update(
            &mut working,
            &mut edits,
            0,
            "box://0".into(),
            Some("old".into()),
        ));
        assert!(edits.is_empty());

        // The dialog showed "old"; another window renamed it to "new" in the meantime.
        let manager = RegisteredFolderManager::new();
        let mut renamed = RegisteredFolder::new("box://0".into());
        renamed.label = Some("new".into());
        manager.load_state(&[renamed]);
        assert!(!manager.apply_edits(&edits));
        assert_eq!(manager.get()[0].label.as_deref(), Some("new"));

        // A label change alone is still recorded.
        assert!(record_update(
            &mut working,
            &mut edits,
            0,
            "box://0".into(),
            None,
        ));
        assert_eq!(edits.len(), 1);
    }

    /// The recorded edits, replayed on the list the dialog opened with, give exactly the dialog's
    /// copy (#2947). A change to the copy that is not recorded, or recorded with the wrong key,
    /// makes the two differ — and then closing would apply something other than what the list
    /// showed.
    #[test]
    fn recorded_edits_replay_to_working_copy() {
        let opened = vec![
            RegisteredFolder::new("C:\\local".into()),
            RegisteredFolder::new("gdrive://root".into()),
            RegisteredFolder::new("box://0".into()),
        ];
        let mut working = opened.clone();
        let mut edits = Vec::new();
        assert!(record_add(
            &mut working,
            &mut edits,
            "https://www.dropbox.com/home/A".into(),
            Some("a".into()),
        ));
        // Duplicates are rejected and not recorded.
        assert!(!record_add(
            &mut working,
            &mut edits,
            "box://0".into(),
            None
        ));
        assert!(!record_update(
            &mut working,
            &mut edits,
            1,
            "box://0".into(),
            None
        ));
        assert!(record_update(
            &mut working,
            &mut edits,
            3,
            "https://www.dropbox.com/home/B".into(),
            Some("b".into()),
        ));
        record_remove(&mut working, &mut edits, 1);
        assert!(record_update(
            &mut working,
            &mut edits,
            1,
            "box://0".into(),
            Some("box".into()),
        ));

        let manager = RegisteredFolderManager::new();
        manager.load_state(&opened);
        manager.apply_edits(&edits);
        let replayed: Vec<_> = manager
            .get()
            .into_iter()
            .map(|f| (f.path, f.label))
            .collect();
        let expected: Vec<_> = working.into_iter().map(|f| (f.path, f.label)).collect();
        assert_eq!(replayed, expected);
    }

    // is_cloud_path / service_name must recognize all 5 clouds (regression of the #777 bug).
    // It used to be limited to 3 variants, missing Dropbox/Box, and service_name fell to "other".

    #[test]
    fn test_is_cloud_path_covers_all_five_services() {
        assert!(is_cloud_path(
            "https://contoso.sharepoint.com/sites/Team/Docs"
        ));
        assert!(is_cloud_path("https://onedrive.live.com/Documents"));
        assert!(is_cloud_path("gdrive://root"));
        assert!(is_cloud_path("https://www.dropbox.com/home/Work"));
        assert!(is_cloud_path("box://0"));
        // Non-cloud
        assert!(!is_cloud_path(r"C:\Users\foo"));
    }

    #[test]
    fn test_service_name_dropbox_and_box_not_other() {
        crate::tests::i18n::init_i18n();
        let other = crate::fl!("cloud-connections-service-other");
        // Dropbox/Box, which used to fall to "other", must get their own names.
        assert_ne!(service_name("https://www.dropbox.com/home/Work"), other);
        assert_ne!(service_name("box://0"), other);
        // The display name is looked up from the single source of the unified scheme registry
        // (the `tree-*` labels; the same text as the old `cloud-connections-service-*`) (#779).
        assert_eq!(
            service_name("https://www.dropbox.com/home/Work"),
            crate::fl!("tree-dropbox")
        );
        assert_eq!(service_name("box://0"), crate::fl!("tree-box"));
        // A non-cloud one is "other".
        assert_eq!(service_name(r"C:\Users\foo"), other);
    }
}
