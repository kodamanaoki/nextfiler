use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::constants::id;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::keyboard::constants::KEY_R;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{PaneController, SearchController, WindowState};
use std::path::PathBuf;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CREATE_POLYGON_RGN_MODE, CreatePen, CreateRectRgn, CreateSolidBrush,
    DeleteObject, HGDIOBJ, HDC, PS_NULL, Polygon, RestoreDC, SaveDC, SelectClipRgn, SelectObject,
    SetPolyFillMode,
};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_ITEMPOSTPAINT, CDDS_PREPAINT, CDRF_DODEFAULT,
    CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, LVM_GETITEMRECT,
    LVM_GETITEMW, LVM_GETTEXTCOLOR, LVN_ITEMCHANGING, LVN_KEYDOWN, LVIF_PARAM,
    LVIR_BOUNDS, LVIR_ICON, LVITEMW, NM_CLICK, NM_CUSTOMDRAW, NM_DBLCLK, NM_RETURN, NM_SETFOCUS,
    NMCUSTOMDRAW, NMHDR, NMITEMACTIVATE, NMLISTVIEW, NMLVKEYDOWN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_COMMAND,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == NM_CUSTOMDRAW {
        return handle_customdraw(state, lparam);
    }

    if code == LVN_KEYDOWN {
        let key_info = lparam.0 as *const NMLVKEYDOWN;
        if !key_info.is_null() {
            let vkey = unsafe { (*key_info).wVKey };
            if vkey == KEY_R {
                // 'R' key
                // Trigger Rename
                unsafe {
                    SendMessageW(
                        window,
                        WM_COMMAND,
                        Some(WPARAM(menu::IDM_EDIT_RENAME)),
                        Some(LPARAM(0)),
                    );
                }
            } else if vkey == VK_BACK.0 {
                if state.ui.search_state.is_searching {
                    // 検索中: クエリ末尾1文字削除、1文字なら検索終了
                    if state.ui.search_state.query.len() > 1 {
                        state.ui.search_state.query.pop();
                        state.ui.search_state.last_match_index = None;
                        KeyboardHandler::perform_search_and_jump(state, false);
                    } else {
                        SearchController::end_search(state, window);
                        PaneController::update_ui_state(state);
                    }
                } else {
                    // Backspace - Go up
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    let current_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .clone();
                    // 遷移前のフォルダ名を取得（フォーカス復帰用）
                    let target_name = current_path.file_name();

                    if let Ok(items) = PaneController::go_up(state, active_idx) {
                        let _ = PaneController::apply_items_to_active_pane(
                            state,
                            items,
                            target_name.as_deref(),
                        );
                        TreeController::sync_tree_with_current_path(state, window);
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_DBLCLK || code == NM_RETURN {
        let nmhdr = lparam.0 as *const NMHDR;
        let id_from = unsafe { (*nmhdr).idFrom } as i32;
        if id_from == id::LIST_VIEW || id_from == id::LIST_VIEW_2 {
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
                PaneController::update_ui_state(state);
            }
            let active_idx = state.ui.pane_manager.active_pane_index;
            let mut target_select_name = Some("".to_string()); // Default to reset to top

            if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .list_view
                && let Some(index) = lv.get_focused_item_index()
                && let Some(item) = state.ui.pane_manager.panes[active_idx]
                    .active_tab()
                    .current_items
                    .get(index as usize)
            {
                match item.file_type {
                    crate::domain::FileType::ParentDir => {
                        // 遷移前のフォルダ名（現在のカレント）を取得
                        let current_path = state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .clone();
                        if let Some(name) = current_path.file_name() {
                            target_select_name = Some(name);
                        }

                        if let Ok(items) = PaneController::go_up(state, active_idx) {
                            let _ = PaneController::apply_items_to_active_pane(
                                state,
                                items,
                                target_select_name.as_deref(),
                            );
                            TreeController::sync_tree_with_current_path(state, window);
                        }
                    }
                    crate::domain::FileType::Directory => {
                        let target_path = if item.path.to_string_lossy().starts_with("::{")
                            || item.path.is_absolute()
                        {
                            // すでに絶対パスまたはシェルパスの場合はそれを使用
                            VirtualPath::from_string(&item.path.to_string_lossy())
                        } else {
                            // 相対的な場合は結合
                            let current = state.ui.pane_manager.panes[active_idx]
                                .active_tab()
                                .navigator
                                .get_current_path();
                            current.join(&item.name)
                        };

                        if let Ok(items) = PaneController::set_path(state, active_idx, target_path)
                        {
                            let _ =
                                PaneController::apply_items_to_active_pane(state, items, Some(""));
                            TreeController::sync_tree_with_current_path(state, window);
                        }
                    }
                    crate::domain::FileType::Archive => {
                        // アーカイブに入る（現在は物理パスからの遷移のみ想定）
                        let path = item.path.clone();
                        let new_path = VirtualPath::Archive {
                            archive_path: path,
                            internal_path: PathBuf::from(""),
                        };
                        if let Ok(items) = PaneController::set_path(state, active_idx, new_path) {
                            let _ =
                                PaneController::apply_items_to_active_pane(state, items, Some(""));
                        }
                    }
                    _ => {
                        // Handle file execution
                        if let Some(shell_fs) = state.services.file_system.as_shell_actionable() {
                            let _ = shell_fs.execute(&item.path, Some(window.0 as isize));
                        }
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_SETFOCUS {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let hwnd_from = unsafe { (*nmhdr).hwndFrom };
            let id_from = unsafe { (*nmhdr).idFrom } as i32;

            // 更新 active_pane_index
            if id_from == crate::presentation::constants::id::LIST_VIEW {
                state.ui.pane_manager.active_pane_index = 0;
            } else if id_from == crate::presentation::constants::id::LIST_VIEW_2 {
                state.ui.pane_manager.active_pane_index = 1;
            }

            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(hwnd_from);
        }
        return Some(LRESULT(0));
    } else if code == NM_CLICK {
        // Handle mouse click
        let nmhdr = lparam.0 as *const NMHDR;
        let item_activate = lparam.0 as *const NMITEMACTIVATE;
        let mut suppress_default = false;
        let mut new_pane_index = None;

        if !item_activate.is_null() {
            let id_from = unsafe { (*nmhdr).idFrom } as i32;
            if id_from == id::LIST_VIEW {
                new_pane_index = Some(0);
            } else if id_from == id::LIST_VIEW_2 {
                new_pane_index = Some(1);
            }

            if unsafe { (*item_activate).iItem } == -1 {
                // Clicked on whitespace
                if let Some(idx) = new_pane_index {
                    state.ui.pane_manager.active_pane_index = idx;
                    if let Some(lv) = &state.ui.pane_manager.panes[idx].active_tab().list_view {
                        lv.set_focus();
                        lv.select_all(false);
                    }
                    // Call update_ui_state to refresh status bar
                    PaneController::update_ui_state(state);
                }
                suppress_default = true;
            } else if let Some(idx) = new_pane_index {
                state.ui.pane_manager.active_pane_index = idx;

                // Check if modifiers are pressed
                let _ctrl_pressed = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                let _shift_pressed = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };

                PaneController::update_ui_state(state);
            }
        }
        if suppress_default {
            return Some(LRESULT(1));
        }
        return Some(LRESULT(0));
    } else if code == LVN_ITEMCHANGING {
        let nmlv = lparam.0 as *const NMLISTVIEW;
        if !nmlv.is_null() {
            let nmlv = unsafe { &*nmlv };
            if nmlv.iItem == 0
                && (nmlv.uChanged.0 & windows::Win32::UI::Controls::LVIF_STATE.0) != 0
            {
                // 状態イメージの変更を検出し、インデックス 0 が ".." の場合は拒否する
                let old_state_image =
                    (nmlv.uOldState & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0) >> 12;
                let new_state_image =
                    (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0) >> 12;

                let active_idx = state.ui.pane_manager.active_pane_index;
                if old_state_image != new_state_image
                    && let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
                    && let Some(item) = pane.active_tab().current_items.first()
                    && item.name == ".."
                {
                    return Some(LRESULT(1)); // 変更をブロック
                }
            }
        }
    }
    None
}

fn handle_customdraw(_state: &mut WindowState, lparam: LPARAM) -> Option<LRESULT> {
    let (nmhdr_ptr, ncd) = (lparam.0 as *const NMHDR, lparam.0 as *const NMCUSTOMDRAW);
    if nmhdr_ptr.is_null() {
        return None;
    }
    let (id_from, draw_stage) = unsafe { ((*nmhdr_ptr).idFrom as i32, (*ncd).dwDrawStage) };
    if id_from != id::LIST_VIEW && id_from != id::LIST_VIEW_2 {
        return None;
    }

    match draw_stage {
        CDDS_PREPAINT => Some(LRESULT(CDRF_NOTIFYITEMDRAW as isize)),
        CDDS_ITEMPREPAINT => Some(LRESULT(CDRF_NOTIFYPOSTPAINT as isize)),
        CDDS_ITEMPOSTPAINT => {
            let (item_index, hdc, hwnd_from) =
                unsafe { ((*ncd).dwItemSpec as i32, (*ncd).hdc, (*nmhdr_ptr).hwndFrom) };

            // lParam bit 0 でチェック状態を確認（state image は常に index 0 = 描画なし）
            let is_checked = unsafe {
                let mut lv_item = LVITEMW {
                    mask: LVIF_PARAM,
                    iItem: item_index,
                    ..Default::default()
                };
                let res = SendMessageW(
                    hwnd_from,
                    LVM_GETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut lv_item as *mut _ as isize)),
                );
                res.0 != 0 && (lv_item.lParam.0 & 1) != 0
            };

            if is_checked {
                let mut icon_rect = RECT {
                    left: LVIR_ICON as i32,
                    ..Default::default()
                };
                let mut bounds_rect = RECT {
                    left: LVIR_BOUNDS as i32,
                    ..Default::default()
                };
                unsafe {
                    SendMessageW(
                        hwnd_from,
                        LVM_GETITEMRECT,
                        Some(WPARAM(item_index as usize)),
                        Some(LPARAM(&mut icon_rect as *mut _ as isize)),
                    );
                    SendMessageW(
                        hwnd_from,
                        LVM_GETITEMRECT,
                        Some(WPARAM(item_index as usize)),
                        Some(LPARAM(&mut bounds_rect as *mut _ as isize)),
                    );

                    // チェックマーク色は常にテキスト色（選択状態に依らず統一）
                    let text_color = {
                        let r = SendMessageW(hwnd_from, LVM_GETTEXTCOLOR, None, None);
                        COLORREF(r.0 as u32)
                    };

                    // state image 列の実際の幅 = アイコン列左端 - 行全体の左端
                    let state_col_w = (icon_rect.left - bounds_rect.left).max(1);
                    let row_h = icon_rect.bottom - icon_rect.top;
                    let check_h = state_col_w.min(row_h);
                    let vert_offset = (row_h - check_h) / 2;
                    let check_rect = RECT {
                        left: bounds_rect.left,
                        top: icon_rect.top + vert_offset,
                        right: icon_rect.left,
                        bottom: icon_rect.top + vert_offset + check_h,
                    };

                    // 非選択行では HDC のクリップが state image 列を除外するため一時解除し、
                    // check_rect 範囲のみに再設定して描画が列外に漏れないようにする
                    let saved_dc = SaveDC(hdc);
                    let _ = SelectClipRgn(hdc, None);
                    let clip_rgn = CreateRectRgn(
                        check_rect.left,
                        check_rect.top,
                        check_rect.right,
                        check_rect.bottom,
                    );
                    let _ = SelectClipRgn(hdc, Some(clip_rgn));
                    draw_checkmark(hdc, &check_rect, text_color);
                    let _ = DeleteObject(HGDIOBJ(clip_rgn.0));
                    let _ = RestoreDC(hdc, saved_dc);
                }
            }
            Some(LRESULT(CDRF_DODEFAULT as isize))
        }
        _ => Some(LRESULT(CDRF_DODEFAULT as isize)),
    }
}

/// SVG (assets/icons/checkmark.svg, viewBox 0 0 16 16) のパス座標を
/// GDI Polygon でスケール描画する。
unsafe fn draw_checkmark(hdc: HDC, rect: &RECT, color: COLORREF) {
    const SVG_PTS: [(f32, f32); 8] = [
        (13.765625, 2.292969),
        (6.824219, 9.234375),
        (2.234375, 4.648438),
        (0.0, 6.882812),
        (4.589844, 11.468750),
        (6.824219, 13.707031),
        (9.058594, 11.468750),
        (16.0, 4.531250),
    ];

    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    let ox = rect.left as f32;
    let oy = rect.top as f32;

    let pts: Vec<POINT> = SVG_PTS
        .iter()
        .map(|(x, y)| POINT {
            x: (ox + x * w / 16.0).round() as i32,
            y: (oy + y * h / 16.0).round() as i32,
        })
        .collect();

    unsafe {
        let hbr = CreateSolidBrush(color);
        let hpen = CreatePen(PS_NULL, 0, COLORREF(0));
        let old_br = SelectObject(hdc, HGDIOBJ(hbr.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(hpen.0));
        SetPolyFillMode(hdc, CREATE_POLYGON_RGN_MODE(2)); // WINDING
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_br);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(hbr.0));
        let _ = DeleteObject(HGDIOBJ(hpen.0));
    }
}
