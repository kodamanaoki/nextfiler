use crate::presentation::icon_helper;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TVE_EXPAND, TVGN_CARET,
    TVGN_ROOT, TVI_LAST, TVI_ROOT, TVIF_IMAGE, TVIF_PARAM, TVIF_SELECTEDIMAGE, TVIF_TEXT,
    TVINSERTSTRUCTW, TVITEMW, TVM_DELETEITEM, TVM_EXPAND, TVM_GETNEXTITEM, TVM_INSERTITEMW,
    TVM_SELECTITEM, TVM_SETEXTENDEDSTYLE, TVM_SETIMAGELIST, TVS_EX_DOUBLEBUFFER, TVS_HASBUTTONS,
    TVS_LINESATROOT, TVS_SHOWSELALWAYS, TVSIL_NORMAL, WC_TREEVIEWW,
};

use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CHILD,
    WS_VISIBLE,
};
use windows::core::w;

pub struct TreeView {
    handle: HWND,
}

impl TreeView {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TREEVIEW_CLASSES,
            };
            InitCommonControlsEx(&icce);

            // TVS_HASLINESを削除（モダンなTreeViewは線なし）
            let style_val = WS_CHILD.0
                | WS_VISIBLE.0
                | WS_BORDER.0
                | TVS_HASBUTTONS
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS;

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(), // フラットな見た目のためWS_EX_CLIENTEDGEを削除
                WC_TREEVIEWW,
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                200, // Initial width
                600,
                parent,
                HMENU(id as isize),
                None,
                None,
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            // Set System Image List
            let image_list = icon_helper::get_system_image_list(true);
            SendMessageW(
                handle,
                TVM_SETIMAGELIST,
                WPARAM(TVSIL_NORMAL as usize),
                LPARAM(image_list.0),
            );

            // ダブルバッファリングを有効化
            SendMessageW(
                handle,
                TVM_SETEXTENDEDSTYLE,
                WPARAM(TVS_EX_DOUBLEBUFFER as usize),
                LPARAM(TVS_EX_DOUBLEBUFFER as isize),
            );

            Ok(Self { handle })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                HWND(0),
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    pub fn insert_item(
        &self,
        text: &str,
        parent: Option<isize>,
        param: isize,
        icon_index: i32,
    ) -> isize {
        unsafe {
            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();

            let tv_item = TVITEMW {
                mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                cchTextMax: text_vec.len() as i32,
                iImage: icon_index,
                iSelectedImage: icon_index,
                lParam: LPARAM(param),
                ..Default::default()
            };

            // Note: TVGN_ROOT is technically a specific value, but hParent takes HTREEITEM.
            // When hParent is TVI_ROOT (which is commonly NULL or a specific constant), it adds to root.
            // In windows crate, TVI_ROOT might be defined. Let's check or assume TVI_ROOT (0xFFFF0000) behavior.
            // Actually, inserting with hParent = 0 adds to root usually, or TVI_ROOT.
            // Let's use TVI_ROOT constant if available, otherwise 0 or TVGN_ROOT.
            // TVGN_ROOT is for GetNextItem.
            // For InsertItem, we use hParent. If None, we want root.
            // Constant TVI_ROOT is usually ((HTREEITEM)0xFFFF0000).

            // Let's rely on `parent` being correct HTREEITEM specific value if strictly child,
            // or 0/TVI_ROOT if root.
            // For safety, let's accept `parent` as isize.

            // Correction: Win32 InsertStruct expects hParent.
            // TVI_ROOT = -65536 (0xFFFF0000)

            let h_parent_val = parent
                .map(windows::Win32::UI::Controls::HTREEITEM)
                .unwrap_or(TVI_ROOT);

            // We need to use TV_INSERTSTRUCTW
            // Win32 metadata structure might differ slightly in rust naming.

            let mut insert_struct = TVINSERTSTRUCTW {
                hParent: h_parent_val,
                hInsertAfter: TVI_LAST, // Add to end
                Anonymous: windows::Win32::UI::Controls::TVINSERTSTRUCTW_0 { item: tv_item },
            };

            let h_item = SendMessageW(
                self.handle,
                TVM_INSERTITEMW,
                WPARAM(0),
                LPARAM(&mut insert_struct as *mut _ as isize),
            );

            h_item.0 as isize
        }
    }

    #[allow(dead_code)]
    pub fn delete_all_items(&self) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_DELETEITEM,
                WPARAM(0),
                LPARAM(TVGN_ROOT as isize),
            );
            // TVM_DELETEITEM with TVI_ROOT deletes all. TVI_ROOT is 0xFFFF0000.
            // Wait, lParam should be HTREEITEM. passing TVI_ROOT deletes all.
            SendMessageW(self.handle, TVM_DELETEITEM, WPARAM(0), LPARAM(TVI_ROOT.0));
        }
    }

    #[allow(dead_code)]
    pub fn expand(&self, h_item: isize) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_EXPAND,
                WPARAM(TVE_EXPAND.0 as usize),
                LPARAM(h_item),
            );
        }
    }

    #[allow(dead_code)]
    pub fn get_selected_item(&self) -> isize {
        unsafe {
            let h_item = SendMessageW(
                self.handle,
                TVM_GETNEXTITEM,
                WPARAM(TVGN_CARET as usize),
                LPARAM(0),
            );
            h_item.0 as isize
        }
    }

    pub fn select_item(&self, h_item: isize) {
        unsafe {
            SendMessageW(
                self.handle,
                TVM_SELECTITEM,
                WPARAM(TVGN_CARET as usize),
                LPARAM(h_item),
            );
        }
    }
}
