use crate::presentation::icon_helper;
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_DATE_CLASSES, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVIF_IMAGE,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVS_EX_CHECKBOXES, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, LVSIL_SMALL, WC_LISTVIEWW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub struct ListView {
    handle: HWND,
}

impl ListView {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            // Initialize Common Controls
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES | ICC_DATE_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);

            let style_val = WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | LVS_REPORT
                | LVS_SHOWSELALWAYS
                | windows::Win32::UI::WindowsAndMessaging::WS_CLIPSIBLINGS.0;
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(), // フラットな見た目のためWS_EX_CLIENTEDGEを削除
                WC_LISTVIEWW,
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                800,
                600, // Initial size, will be resized by parent
                Some(parent),
                Some(HMENU(id as isize as *mut _)), // Use ID as hMenu for child windows
                None,                               // Instance
                None,
            )?;

            // 拡張スタイルを設定（モダンな外観）
            let extended_styles = LVS_EX_CHECKBOXES | LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT;
            SendMessageW(
                handle,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(extended_styles as isize)),
            );

            // Set System Image List
            let image_list = icon_helper::get_system_image_list(true);
            SendMessageW(
                handle,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(image_list.0)),
            );

            Ok(Self { handle })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_subitem(&self, item_index: i32, subitem_index: i32, text: &str) {
        unsafe {
            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let mut item = windows::Win32::UI::Controls::LVITEMW {
                mask: windows::Win32::UI::Controls::LVIF_TEXT,
                iItem: item_index,
                iSubItem: subitem_index,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                cchTextMax: text_vec.len() as i32,
                ..Default::default()
            };
            let _ = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }
}

impl super::specs::ListViewOperation for ListView {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
        }
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                None,
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let cmd = if visible {
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW
            } else {
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE
            };
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(self.handle, cmd);
        }
    }

    fn set_columns(&self, theme: &Theme) {
        unsafe {
            // 既存のカラムをすべて削除
            loop {
                let res = SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_DELETECOLUMN,
                    Some(WPARAM(0)),
                    None,
                );
                if res.0 == 0 {
                    break;
                }
            }

            let columns = [
                (
                    crate::fl!("label-col-name"),
                    theme.scale(200),
                    windows::Win32::UI::Controls::LVCFMT_LEFT,
                ),
                (
                    crate::fl!("label-col-size"),
                    theme.scale(100),
                    windows::Win32::UI::Controls::LVCFMT_RIGHT,
                ),
                (
                    crate::fl!("label-col-type"),
                    theme.scale(100),
                    windows::Win32::UI::Controls::LVCFMT_LEFT,
                ),
                (
                    crate::fl!("label-col-modified"),
                    theme.scale(150),
                    windows::Win32::UI::Controls::LVCFMT_LEFT,
                ),
            ];

            for (index, (name, width, fmt)) in columns.iter().enumerate() {
                let mut text: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

                let mut col = windows::Win32::UI::Controls::LVCOLUMNW {
                    mask: windows::Win32::UI::Controls::LVCF_FMT
                        | windows::Win32::UI::Controls::LVCF_WIDTH
                        | windows::Win32::UI::Controls::LVCF_TEXT
                        | windows::Win32::UI::Controls::LVCF_SUBITEM,
                    fmt: *fmt,
                    cx: *width,
                    pszText: windows::core::PWSTR(text.as_mut_ptr()),
                    cchTextMax: text.len() as i32,
                    iSubItem: index as i32,
                    ..Default::default()
                };

                let _ = SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_INSERTCOLUMNW,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut col as *mut _ as isize)),
                );
            }
        }
    }

    fn add_item(
        &self,
        index: i32,
        name: &str,
        size: &str,
        type_: &str,
        modified: &str,
        icon_index: i32,
    ) {
        unsafe {
            // Insert item (Row)
            let mut text_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut item = windows::Win32::UI::Controls::LVITEMW {
                mask: windows::Win32::UI::Controls::LVIF_TEXT | LVIF_IMAGE,
                iItem: index,
                iSubItem: 0,
                pszText: windows::core::PWSTR(text_name.as_mut_ptr()),
                cchTextMax: text_name.len() as i32,
                iImage: icon_index,
                ..Default::default()
            };
            let res = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );

            let actual_index = res.0 as i32;
            if actual_index == -1 {
                return;
            }

            // Set SubItems
            self.set_subitem(actual_index, 0, name);
            self.set_subitem(actual_index, 1, size);
            self.set_subitem(actual_index, 2, type_);
            self.set_subitem(actual_index, 3, modified);
        }
    }

    fn set_item_state_image(&self, index: i32, image_index: i32) {
        unsafe {
            let state_val = (image_index as u32) << 12;
            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0,
            );
            let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_val);

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn delete_all_items(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_DELETEALLITEMS,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
    }

    fn get_selected_item_index(&self) -> Option<i32> {
        unsafe {
            let idx = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_GETNEXTITEM,
                Some(WPARAM(u32::MAX as usize)), // -1 to start searching from beginning
                Some(LPARAM(windows::Win32::UI::Controls::LVNI_SELECTED as isize)),
            );
            if idx.0 != -1 {
                Some(idx.0 as i32)
            } else {
                None
            }
        }
    }

    fn get_selected_item_indices(&self) -> Vec<i32> {
        let mut indices = Vec::new();
        unsafe {
            let mut idx = -1;
            loop {
                let next_idx = SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_GETNEXTITEM,
                    Some(WPARAM(idx as usize)),
                    Some(LPARAM(windows::Win32::UI::Controls::LVNI_SELECTED as isize)),
                );
                if next_idx.0 == -1 {
                    break;
                }
                indices.push(next_idx.0 as i32);
                idx = next_idx.0 as i32;
            }
        }
        indices
    }

    fn get_focused_item_index(&self) -> Option<i32> {
        unsafe {
            let idx = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_GETNEXTITEM,
                Some(WPARAM(u32::MAX as usize)),
                Some(LPARAM(windows::Win32::UI::Controls::LVNI_FOCUSED as isize)),
            );
            if idx.0 != -1 {
                Some(idx.0 as i32)
            } else {
                None
            }
        }
    }

    fn ensure_visible(&self, index: i32) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_ENSUREVISIBLE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(0)), // Partial ok
            );
        }
    }

    fn set_selected_item(&self, index: i32) {
        unsafe {
            let mask_val = windows::Win32::UI::Controls::LVIS_SELECTED.0
                | windows::Win32::UI::Controls::LVIS_FOCUSED.0;
            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask_val);

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state: mask,
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn get_item_count(&self) -> i32 {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_GETITEMCOUNT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as i32
        }
    }

    fn is_selected(&self, index: i32) -> bool {
        unsafe {
            // Get state image index
            let state = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_GETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(
                    windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0 as isize,
                )),
            )
            .0 as u32;

            // Check if state image index is 2 (Checked)
            // Mask is 0xF000, shift is 12
            let image_index = (state & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0) >> 12;
            image_index == 2
        }
    }

    fn toggle_selection(&self, index: i32) {
        unsafe {
            // 親フォルダー ".." はトグル不可にする
            if index == 0 {
                let mut text_buf = [0u16; 8];
                let mut lv_item = windows::Win32::UI::Controls::LVITEMW {
                    mask: windows::Win32::UI::Controls::LVIF_TEXT,
                    iItem: 0,
                    iSubItem: 0,
                    pszText: windows::core::PWSTR(text_buf.as_mut_ptr()),
                    cchTextMax: text_buf.len() as i32,
                    ..Default::default()
                };
                let res = SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_GETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut lv_item as *mut _ as isize)),
                );
                if res.0 != 0 {
                    let name = String::from_utf16_lossy(&text_buf);
                    if name.starts_with("..") {
                        return;
                    }
                }
            }

            // Get current state to determine what to set
            let is_sel = self.is_selected(index);
            // 1 = Unchecked, 2 = Checked
            let new_image_index = if is_sel { 1 } else { 2 };
            let state_val = new_image_index << 12;

            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0,
            );
            let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_val);

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn select_all(&self, select: bool) {
        unsafe {
            // 2 = Checked, 1 = Unchecked
            let new_image_index = if select { 2 } else { 1 };
            let state_val = new_image_index << 12;

            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0,
            );
            let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_val);

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            let count = self.get_item_count();
            for i in 0..count {
                // 親フォルダー ".." (通常インデックス 0) はスキップする
                if i == 0 {
                    let mut text_buf = [0u16; 4];
                    let mut lv_item = windows::Win32::UI::Controls::LVITEMW {
                        mask: windows::Win32::UI::Controls::LVIF_TEXT,
                        iItem: 0,
                        iSubItem: 0,
                        pszText: windows::core::PWSTR(text_buf.as_mut_ptr()),
                        cchTextMax: text_buf.len() as i32,
                        ..Default::default()
                    };
                    let res = SendMessageW(
                        self.handle,
                        windows::Win32::UI::Controls::LVM_GETITEMW,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut lv_item as *mut _ as isize)),
                    );
                    if res.0 != 0 {
                        let name = String::from_utf16_lossy(&text_buf);
                        if name.starts_with("..") {
                            continue;
                        }
                    }
                }

                SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                    Some(WPARAM(i as usize)),
                    Some(LPARAM(&mut item as *mut _ as isize)),
                );
            }
        }
    }

    fn remove_selection_and_focus(&self, index: i32) {
        unsafe {
            let mask_val = windows::Win32::UI::Controls::LVIS_SELECTED.0
                | windows::Win32::UI::Controls::LVIS_FOCUSED.0;
            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask_val);
            let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(0); // Clear bits

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM(index as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn has_any_checked(&self) -> bool {
        let count = self.get_item_count();
        for i in 0..count {
            if self.is_selected(i) {
                return true;
            }
        }
        false
    }

    /// 全アイテムの選択とフォーカスを解除
    fn clear_all_selection_and_focus(&self) {
        unsafe {
            let mask_val = windows::Win32::UI::Controls::LVIS_SELECTED.0
                | windows::Win32::UI::Controls::LVIS_FOCUSED.0;
            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask_val);
            let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(0); // Clear bits

            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state,
                ..Default::default()
            };

            // -1 to target all items
            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::LVM_SETITEMSTATE,
                Some(WPARAM((-1i32) as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    /// テーマとフォントを適用する
    fn apply_theme(&self, theme: &Theme, font: HFONT) {
        unsafe {
            // フォントの適用
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)), // Redraw
            );

            // テーマ（ダークモード等）の適用
            let mode = theme.get_current_mode();
            let sub_class = match mode {
                crate::presentation::theme::ThemeMode::Dark => w!("DarkMode_Explorer"),
                _ => w!("Explorer"),
            };

            let _ = windows::Win32::UI::Controls::SetWindowTheme(
                self.handle,
                sub_class,
                PCWSTR::null(),
            );
        }
    }
}

impl Drop for ListView {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
