use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CBN_SELCHANGE, SendMessageW,
};

pub struct ControlEventHandler;

impl ControlEventHandler {
    pub fn handle(_window: HWND, state: &mut WindowState, id: u32, code: u32) -> Option<LRESULT> {
        // AddressBar ID (2)
        // AddressBar ID (1), DriveBar ID (2) - constants::id に合わせる
        const ID_ADDRESSBAR: u32 = 1;
        const ID_DRIVEBAR: u32 = 2;

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE
                && let Some(tb) = &state.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
                && let Some(drive_str) = db.get_selected_drive()
            {
                let path = PathBuf::from(&drive_str);
                let active_idx = state.pane_manager.active_pane_index;
                let vpath = crate::domain::virtual_path::VirtualPath::from_physical(path);
                if state.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(vpath)
                    .is_ok()
                {
                    state.history_manager.add_history(drive_str.clone());
                    if let Some(ab) = &state.ui_components.address_bar {
                        ab.add_history(&drive_str);
                    }
                    let _ = state.refresh_active_pane(Some(""));
                    if let Some(lv) = &state.pane_manager.panes[active_idx].active_tab().list_view {
                        let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                    }
                }
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR && code == CBN_SELCHANGE {
            if let Some(ab) = &state.ui_components.address_bar {
                let index = unsafe {
                    SendMessageW(
                        ab.get_handle(),
                        CB_GETCURSEL,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    )
                    .0
                };

                if index >= 0 {
                    let len = unsafe {
                        SendMessageW(
                            ab.get_handle(),
                            CB_GETLBTEXTLEN,
                            Some(WPARAM(index as usize)),
                            Some(LPARAM(0)),
                        )
                        .0
                    };

                    if len > 0 {
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        unsafe {
                            SendMessageW(
                                ab.get_handle(),
                                CB_GETLBTEXT,
                                Some(WPARAM(index as usize)),
                                Some(LPARAM(buffer.as_mut_ptr() as isize)),
                            );
                        }
                        let path_str = String::from_utf16_lossy(&buffer[..len as usize]);
                        let path = PathBuf::from(&path_str);
                        let active_idx = state.pane_manager.active_pane_index;
                        let vpath = crate::domain::virtual_path::VirtualPath::from_physical(path);
                        if state.pane_manager.panes[active_idx]
                            .active_tab_mut()
                            .navigator
                            .set_path(vpath)
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(None);
                            if let Some(lv) =
                                &state.pane_manager.panes[active_idx].active_tab().list_view
                            {
                                let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                            }
                        }
                    }
                }
            }
            return Some(LRESULT(0));
        }

        None
    }
}
