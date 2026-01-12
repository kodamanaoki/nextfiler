use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW,
    WS_CHILD, WS_VISIBLE, WS_BORDER,
    WS_EX_CLIENTEDGE, HMENU, WINDOW_STYLE,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_LISTVIEW_CLASSES,
    WC_LISTVIEWW, LVS_REPORT, LVS_SHOWSELALWAYS,
};

pub struct ListView {
    handle: HWND,
}

impl ListView {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            // Initialize Common Controls
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            InitCommonControlsEx(&icce);

            let handle = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                WC_LISTVIEWW,
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(LVS_REPORT | LVS_SHOWSELALWAYS) | WS_BORDER,
                0, 0, 800, 600, // Initial size, will be resized by parent
                parent,
                HMENU(id as isize), // Use ID as hMenu for child windows
                None, // Instance
                None,
            );
            
            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            Ok(Self { handle })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn resize(&self, width: i32, height: i32) {
        unsafe {
             windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                HWND(0),
                0, 0,
                width, height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
            );
        }
    }

    pub fn set_columns(&self) {
        unsafe {
            let columns = [
                ("Name", 200, windows::Win32::UI::Controls::LVCFMT_LEFT),
                ("Size", 100, windows::Win32::UI::Controls::LVCFMT_RIGHT),
                ("Type", 100, windows::Win32::UI::Controls::LVCFMT_LEFT),
                ("Modified", 150, windows::Win32::UI::Controls::LVCFMT_LEFT),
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

                SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::LVM_INSERTCOLUMNW,
                    WPARAM(index),
                    LPARAM(&mut col as *mut _ as isize),
                );
            }
        }
    }

    pub fn add_item(&self, index: i32, name: &str, size: &str, type_: &str, modified: &str) {
        unsafe {
            // Insert item (Row)
            let mut text_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut item = windows::Win32::UI::Controls::LVITEMW {
                mask: windows::Win32::UI::Controls::LVIF_TEXT,
                iItem: index,
                iSubItem: 0,
                pszText: windows::core::PWSTR(text_name.as_mut_ptr()),
                cchTextMax: text_name.len() as i32,
                ..Default::default()
            };
            SendMessageW(self.handle, windows::Win32::UI::Controls::LVM_INSERTITEMW, WPARAM(0), LPARAM(&mut item as *mut _ as isize));

            // Set SubItems
            self.set_subitem(index, 1, size);
            self.set_subitem(index, 2, type_);
            self.set_subitem(index, 3, modified);
        }
    }

    pub fn delete_all_items(&self) {
        unsafe {
            SendMessageW(self.handle, windows::Win32::UI::Controls::LVM_DELETEALLITEMS, WPARAM(0), LPARAM(0));
        }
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
            SendMessageW(self.handle, windows::Win32::UI::Controls::LVM_SETITEMTEXTW, WPARAM(item_index as usize), LPARAM(&mut item as *mut _ as isize));
        }
    }

    pub fn get_selected_item_index(&self) -> Option<i32> {
        unsafe {
            let idx = SendMessageW(
                self.handle, 
                windows::Win32::UI::Controls::LVM_GETNEXTITEM, 
                WPARAM(u32::MAX as usize), // -1 to start searching from beginning
                LPARAM(windows::Win32::UI::Controls::LVNI_SELECTED as isize)
            );
            if idx.0 != -1 {
                Some(idx.0 as i32)
            } else {
                None
            }
        }
    }

    pub fn set_selected_item(&self, index: i32) {
        unsafe {
            let mask_val = windows::Win32::UI::Controls::LVIS_SELECTED.0 | windows::Win32::UI::Controls::LVIS_FOCUSED.0;
            let mask = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask_val);
            
            let mut item = windows::Win32::UI::Controls::LVITEMW {
                stateMask: mask,
                state: mask,
                ..Default::default()
            };
            
            SendMessageW(
                self.handle, 
                windows::Win32::UI::Controls::LVM_SETITEMSTATE, 
                WPARAM(index as usize), 
                LPARAM(&mut item as *mut _ as isize)
            );
        }
    }
}
