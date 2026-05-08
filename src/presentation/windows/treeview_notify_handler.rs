use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::TreeViewOperation;
use crate::presentation::windows::window_state::{
    PaneController, SearchController, TreeController, WindowState,
};
use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::UI::Controls::{
    NM_SETFOCUS, NMHDR, NMTREEVIEWW, TVE_EXPAND, TVN_ITEMEXPANDEDW, TVN_ITEMEXPANDINGW,
    TVN_SELCHANGEDW,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == TVN_SELCHANGEDW {
        if state.ui.tree_view_state.ignore_selection_change {
            return Some(LRESULT(0));
        }
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let h_item = unsafe { (*nm_tree).itemNew.hItem };
            let path_opt = state.ui.tree_view_state.item_map.get(&h_item.0).cloned();
            if let Some(path) = path_opt {
                let active_idx = state.ui.pane_manager.active_pane_index;
                // シェルパーシング名かどうかを VirtualPath の共通判定メソッドで判別する。
                // to_string_lossy を経由した再パースを避けることで非Unicode文字を含むパスの劣化を防ぐ。
                let lossy = path.to_string_lossy();
                let vpath = if VirtualPath::is_shell_parsing_name(&lossy) {
                    VirtualPath::Shell(lossy.into_owned())
                } else if lossy == "sharepoint-root://"
                    || lossy.starts_with("sharepoint-site://")
                    || lossy == "onedrive-root://"
                {
                    // クラウドストレージのコンテナノードはナビゲートしない
                    return Some(LRESULT(0));
                } else {
                    // SharePoint URL 等を正しく VirtualPath に変換する
                    VirtualPath::from_string(&lossy)
                };
                if let Ok(items) = PaneController::set_path(state, active_idx, vpath) {
                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    let _ = PaneController::apply_items_to_active_pane(state, items, None);
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_SETFOCUS {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let hwnd_from = unsafe { (*nmhdr).hwndFrom };
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::TreeView;
            state.ui.last_focused_hwnd = Some(hwnd_from);
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDINGW {
        let nm_tree = lparam.0 as *const NMTREEVIEWW;
        if !nm_tree.is_null() {
            let action = unsafe { (*nm_tree).action };
            if action.0 == TVE_EXPAND.0 {
                let h_item = unsafe { (*nm_tree).itemNew.hItem };
                let h_item_isize = h_item.0;

                // Check for dummy child and populate if needed
                // data.populate_tree_children handles the check for dummy item (empty text)
                // so we can just call it directly. It is idempotent for already populated items.
                if let Some(path) = state
                    .ui
                    .tree_view_state
                    .item_map
                    .get(&h_item_isize)
                    .cloned()
                {
                    TreeController::populate_tree_children(state, window, h_item_isize, &path);
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == TVN_ITEMEXPANDEDW {
        // 描画崩れを防ぐために強制再描画を行う
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.invalidate();
        }
        return Some(LRESULT(0));
    }
    None
}
