use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{
    HTREEITEM, NMHDR, NMTREEVIEWW, TVE_EXPAND, TVGN_CHILD, TVIF_TEXT, TVITEMW, TVM_DELETEITEM,
    TVM_GETITEMW, TVM_GETNEXTITEM, TVN_ITEMEXPANDEDW, TVN_ITEMEXPANDINGW, TVN_SELCHANGEDW,
};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

pub unsafe fn handle(
    state: &mut WindowState,
    _window: windows::Win32::Foundation::HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == TVN_SELCHANGEDW {
        if state.ignore_tree_selection_change {
            return Some(LRESULT(0));
        }
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let h_item = unsafe { (*nm_tree).itemNew.hItem };
            let path_opt = state.tree_item_map.get(&h_item.0).cloned();
            if let Some(path) = path_opt {
                let active_idx = state.active_pane_index;
                // TreeViewからの選択は物理パスとみなして遷移
                if state.panes[active_idx]
                    .navigator
                    .set_path(VirtualPath::from_physical(path))
                    .is_ok()
                {
                    let _ = state.refresh_active_pane(None);
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDINGW {
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let action = unsafe { (*nm_tree).action };
            if action.0 == TVE_EXPAND.0 {
                let h_item = unsafe { (*nm_tree).itemNew.hItem };
                let h_item_isize = h_item.0;

                // Check for dummy child
                if let Some(tv) = &state.tree_view {
                    let tv_hwnd = tv.get_handle();
                    unsafe {
                        let h_child = SendMessageW(
                            tv_hwnd,
                            TVM_GETNEXTITEM,
                            Some(WPARAM(TVGN_CHILD as usize)),
                            Some(LPARAM(h_item_isize)),
                        );

                        if h_child.0 != 0 {
                            // Check text
                            let mut buffer = [0u16; 256];
                            let mut item = TVITEMW {
                                mask: TVIF_TEXT,
                                hItem: HTREEITEM(h_child.0),
                                pszText: windows::core::PWSTR(buffer.as_mut_ptr()),
                                cchTextMax: 256,
                                ..Default::default()
                            };

                            SendMessageW(
                                tv_hwnd,
                                TVM_GETITEMW,
                                Some(WPARAM(0)),
                                Some(LPARAM(&mut item as *mut _ as isize)),
                            );

                            let text = String::from_utf16_lossy(&buffer);
                            let trimmed = text.trim_matches(char::from(0));

                            if trimmed.is_empty() {
                                // It is dummy, delete it and populate
                                SendMessageW(
                                    tv_hwnd,
                                    TVM_DELETEITEM,
                                    Some(WPARAM(0)), // Not used for TVM_DELETEITEM
                                    Some(LPARAM(h_child.0)), // Handle of the item to delete
                                );
                                if let Some(path) = state.tree_item_map.get(&h_item_isize).cloned()
                                {
                                    // TreeView population always uses local_fs (Physical)
                                    if let Ok(items) = state.file_system.list_directory(&path) {
                                        let mut dirs: Vec<_> = items
                                            .into_iter()
                                            .filter(|i| i.file_type.is_dir())
                                            .collect();
                                        // Sort dirs
                                        dirs.sort_by(|a, b| a.name.cmp(&b.name));

                                        for dir in dirs {
                                            if dir.name == "." || dir.name == ".." {
                                                continue;
                                            }
                                            let icon_index =
                                                crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                                            let h_new = tv.insert_item(
                                                &dir.name,
                                                Some(h_item_isize),
                                                0,
                                                icon_index,
                                            );
                                            state.tree_item_map.insert(h_new, dir.path.clone());
                                            // Add dummy to child
                                            tv.insert_item("", Some(h_new), 0, -1);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDEDW {
        // 描画崩れを防ぐために強制再描画を行う
        if let Some(tv) = &state.tree_view {
            unsafe {
                use windows::Win32::Graphics::Gdi::InvalidateRect;
                let _ = InvalidateRect(Some(tv.get_handle()), None, true);
            }
        }
        return Some(LRESULT(0));
    }
    None
}
