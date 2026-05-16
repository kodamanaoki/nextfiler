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
    WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::RegisteredFolder;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::constants::id;
use crate::presentation::dialogs::cloud_connection_edit_dialog::CloudConnectionEditDialog;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams, scale_to_dpi as s};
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
const BUTTON_AREA_TOP_Y: i32 = LISTVIEW_Y + LISTVIEW_HEIGHT + 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP_Y + 12;
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

const ALL_CONTROL_IDS: [i32; 5] = [
    ID_LISTVIEW, ID_BTN_ADD, ID_BTN_EDIT, ID_BTN_DELETE, ID_BTN_CLOSE,
];

fn is_cloud_path(path: &str) -> bool {
    matches!(
        VirtualPath::from_string(path),
        VirtualPath::SharePoint { .. } | VirtualPath::OneDrive { .. } | VirtualPath::GoogleDrive { .. }
    )
}

fn service_name(path: &str) -> String {
    match VirtualPath::from_string(path) {
        VirtualPath::SharePoint { .. } => crate::fl!("cloud-connections-service-sharepoint"),
        VirtualPath::OneDrive { .. } => crate::fl!("cloud-connections-service-onedrive"),
        VirtualPath::GoogleDrive { .. } => crate::fl!("cloud-connections-service-google-drive"),
        _ => crate::fl!("cloud-connections-service-other"),
    }
}

/// cloud エントリのみを working_folders から抽出し (working_index, folder) のペアを返す。
fn cloud_entries(folders: &[RegisteredFolder]) -> Vec<(usize, RegisteredFolder)> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| is_cloud_path(&f.path))
        .map(|(i, f)| (i, f.clone()))
        .collect()
}

struct DialogState {
    working_folders: Vec<RegisteredFolder>,
    changed: bool,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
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

        let lv_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
        );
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
            (&crate::fl!("cloud-connections-col-service"), s(LISTVIEW_COL_WIDTHS[0], dpi)),
            (&crate::fl!("cloud-connections-col-label"), s(LISTVIEW_COL_WIDTHS[1], dpi)),
            (&crate::fl!("cloud-connections-col-path"), s(LISTVIEW_COL_WIDTHS[2], dpi)),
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
        for ((label, ctrl_id), x) in btn_labels.iter().zip(btn_xs.iter()) {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE | WS_TABSTOP)
                .rect_raw(*x, s(BUTTON_Y, dpi), s(96, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id)
                .build()?;
        }

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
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
                let label = folder.display_label().to_string();
                let path = folder.path.clone();

                let cols = [svc, label, path];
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

    fn handle_add(&mut self, window: HWND) {
        if let Some((new_path, new_label)) =
            CloudConnectionEditDialog::show(window, self.h_font, None, None)
        {
            // 重複チェック
            if self.working_folders.iter().any(|f| f.path == new_path) {
                return;
            }
            let mut folder = RegisteredFolder::new(new_path);
            folder.label = new_label;
            self.working_folders.push(folder);
            self.changed = true;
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
        if let Some((new_path, new_label)) = CloudConnectionEditDialog::show(
            window,
            self.h_font,
            Some(&folder.path),
            Some(initial_label),
        ) {
            // パスが変わった場合、別エントリと重複していないか確認
            if new_path != self.working_folders[working_idx].path
                && self.working_folders.iter().any(|f| f.path == new_path)
            {
                return;
            }
            self.working_folders[working_idx].path = new_path;
            self.working_folders[working_idx].label = new_label;
            self.changed = true;
        }
    }

    fn handle_delete(&mut self, window: HWND) {
        let Some(sel_row) = Self::selected_row(window) else {
            return;
        };
        let entries = cloud_entries(&self.working_folders);
        if let Some((working_idx, _)) = entries.get(sel_row) {
            self.working_folders.remove(*working_idx);
            self.changed = true;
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
            log::error!("CloudConnectionsDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        self.refresh_list(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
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
        }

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
                for (i, &w) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(w, dpi) as isize)),
                    );
                }
            }

            let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 4, dpi);
            let btn_ids = [ID_BTN_ADD, ID_BTN_EDIT, ID_BTN_DELETE, ID_BTN_CLOSE];
            for (ctrl_id, x) in btn_ids.iter().zip(btn_xs.iter()) {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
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

pub struct CloudConnectionsDialog;

impl CloudConnectionsDialog {
    /// クラウドストレージ接続先の管理ダイアログをモーダルで表示する。
    /// 変更があった場合 `manager.load_state()` で反映し `true` を返す。
    pub fn show(parent: HWND, h_font: HFONT, manager: &RegisteredFolderManager) -> bool {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let working_folders = manager.get();
        let state = Rc::new(RefCell::new(DialogState {
            working_folders,
            changed: false,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("cloud-connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerCloudConnectionsDialog"),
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
                let st = state.borrow();
                if st.changed {
                    manager.load_state(&st.working_folders);
                }
                st.changed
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
