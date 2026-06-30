use super::pane_layout::{PaneLayoutStrategy, dual::DualPaneLayout, single::SinglePaneLayout};
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::specs::AddressBarOperation;
use crate::presentation::constants::layout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GetClientRect, HDWP, IDC_SIZEWE,
    LoadCursorW, SM_CXVSCROLL, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
};

pub struct MainWindowLayout;

impl MainWindowLayout {
    /// # Safety
    ///
    /// This function is unsafe because it performs Win32 layout operations on a window handle.
    pub unsafe fn layout(_window: HWND, state: &mut WindowState, width: i32, height: i32) {
        // Create a DeferWindowPos handle
        let mut hdwp = unsafe { BeginDeferWindowPos(10).unwrap_or_default() };

        let header_height = unsafe { Self::layout_header(&mut hdwp, state, width) };
        let sb_height = unsafe { Self::layout_status_bar(&mut hdwp, state, width, height) };
        unsafe { Self::layout_content(&mut hdwp, state, width, height, header_height, sb_height) };

        let _ = unsafe { EndDeferWindowPos(hdwp) };
    }

    unsafe fn layout_header(hdwp: &mut HDWP, state: &mut WindowState, width: i32) -> i32 {
        let theme = &state.ui.theme_state.theme;
        let top_margin = theme.scale(layout::TOP_MARGIN);
        let side_margin = theme.scale(layout::SIDE_MARGIN);

        // 基準となる各パーツの「実効的な高さ」を定義
        let ab_height = theme.scale(layout::ADDRESS_BAR_HEIGHT - 6); // 枠を少し詰め、中身に寄せる
        let tb_height = theme.scale(layout::TOOLBAR_HEIGHT - 4); // 同上の調整

        let bridge_gap = theme.scale(2); // 4px -> 2px に削減
        let bottom_gap = theme.scale(2); // layout::BOTTOM_MARGIN -> 固定 2px に削減

        // 各コンポーネントのY座標を順番に確定（累積誤差を防ぐ）
        let ab_y = top_margin;
        let tb_y = ab_y + ab_height + bridge_gap;

        let total_header_height = tb_y + tb_height + bottom_gap;

        // 1. Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let dropdown_height = theme.scale(200);
            ab.set_item_height(-1, ab_height);

            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    ab.get_handle(),
                    None,
                    side_margin,
                    ab_y,
                    width - side_margin * 2,
                    dropdown_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }

        // 1b. 即時フィルタ入力欄（#642）。アドレスバーと同じ矩形に重ねて置く（可視性は
        // FilterController が切り替える）。COMBOBOX のような大きなドロップダウン高は不要なので
        // 行の実効高 ab_height に合わせる。
        if let Some(fi) = &state.ui.ui_components.filter_input {
            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    fi.get_handle(),
                    None,
                    side_margin,
                    ab_y,
                    width - side_margin * 2,
                    ab_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }

        // 2. Toolbar
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.resize(side_margin, tb_y, width - side_margin * 2, tb_height);
        }

        total_header_height
    }

    unsafe fn layout_status_bar(
        hdwp: &mut HDWP,
        state: &WindowState,
        width: i32,
        height: i32,
    ) -> i32 {
        let theme = &state.ui.theme_state.theme;
        let sb_height = theme.scale(layout::STATUS_BAR_HEIGHT);
        if let Some(sb) = &state.ui.ui_components.status_bar {
            // 右端にクラウドアイコン表示領域を確保。
            // 必要幅はアイコン数に応じて cloud_status_icons 側で算出する（px）。
            // 最終パートの SB_GETRECT.right はサイズグリップ幅を除いた値を返すため、
            // その分も上乗せして確保しないと最左アイコンが見切れる。
            let grip = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, theme.dpi) };
            let icon_area = CloudStatusIcons::required_width_px(theme.dpi) + grip;
            let mut pt0 = width - icon_area;
            if pt0 < 100 {
                pt0 = 100;
            }
            sb.set_parts(&[pt0, -1]);
            sb.set_part_owner_draw(1);

            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    sb.get_handle(),
                    None,
                    0,
                    height - sb_height,
                    width,
                    sb_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }
        sb_height
    }

    unsafe fn layout_content(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        width: i32,
        height: i32,
        header_height: i32,
        sb_height: i32,
    ) {
        let gap = state.ui.theme_state.theme.scale(layout::SIDE_MARGIN);
        let list_y = header_height;
        let list_height = if height > header_height + sb_height {
            height - header_height - sb_height
        } else {
            0
        };

        let tree_width = if state.ui.layout_state.show_tree_view {
            (width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };

        if let Some(tv) = &state.ui.tree_view_state.view {
            let cmd = if state.ui.layout_state.show_tree_view {
                SW_SHOW
            } else {
                SW_HIDE
            };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(tv.get_handle(), cmd)
            };

            if state.ui.layout_state.show_tree_view {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        tv.get_handle(),
                        None,
                        0,
                        list_y,
                        tree_width,
                        list_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp)
                };
            }
        }

        // List View Content Area
        let content_x = if state.ui.layout_state.show_tree_view {
            tree_width + gap
        } else {
            0
        };
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        unsafe {
            Self::layout_panes(hdwp, state, content_x, content_width, list_y, list_height);
        }
    }

    unsafe fn layout_panes(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        content_x: i32,
        content_width: i32,
        list_y: i32,
        list_height: i32,
    ) {
        let pane_count = state.ui.pane_manager.panes.len();
        let strategy: Box<dyn PaneLayoutStrategy> = if pane_count == 2 {
            Box::new(DualPaneLayout)
        } else {
            Box::new(SinglePaneLayout)
        };

        unsafe {
            strategy.layout(hdwp, state, content_x, content_width, list_y, list_height);
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse button capture and raw pointer operations.
    pub unsafe fn handle_lbutton_down(
        window: HWND,
        state: &mut WindowState,
        x: i32,
        _y: i32,
    ) -> bool {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let theme = &state.ui.theme_state.theme;
        let gap = theme.scale(layout::SIDE_MARGIN);

        let tree_width = if state.ui.layout_state.show_tree_view {
            (width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        // Check Tree Splitter
        if state.ui.layout_state.show_tree_view
            && (x - tree_width).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE)
        {
            state.ui.layout_state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_rel =
                (state.ui.layout_state.pane_splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            if (x - split_x_abs).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE) {
                state.ui.layout_state.is_dragging_pane_splitter = true;
                unsafe {
                    SetCapture(window);
                }
                return true;
            }
        }
        false
    }

    /// # Safety
    ///
    /// This function is unsafe because it releases Win32 mouse capture.
    pub unsafe fn handle_lbutton_up(_window: HWND, state: &mut WindowState) {
        let mut released = false;
        if state.ui.layout_state.is_dragging_pane_splitter {
            state.ui.layout_state.is_dragging_pane_splitter = false;
            released = true;
        }
        if state.ui.layout_state.is_dragging_tree_splitter {
            state.ui.layout_state.is_dragging_tree_splitter = false;
            released = true;
        }

        if released {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse movement and coordinate transformations.
    pub unsafe fn handle_mouse_move(window: HWND, state: &mut WindowState, x: i32, _y: i32) {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let theme = &state.ui.theme_state.theme;
        let gap = theme.scale(layout::SIDE_MARGIN);

        let tree_width = if state.ui.layout_state.show_tree_view {
            (width as f32 * state.ui.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        let split_x_rel = if count == 2 {
            (state.ui.layout_state.pane_splitter_pos * content_width as f32) as i32
        } else {
            0
        };
        let split_x_abs = content_x + split_x_rel;

        // Cursor change logic
        let near_tree_split = state.ui.layout_state.show_tree_view
            && (x - tree_width).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE);
        let near_pane_split = count == 2
            && (x - split_x_abs).abs() < theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE);

        if state.ui.layout_state.is_dragging_pane_splitter
            || state.ui.layout_state.is_dragging_tree_splitter
            || near_tree_split
            || near_pane_split
        {
            unsafe {
                let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                SetCursor(Some(cursor));
            }
        }

        // Handle Tree Resize
        if state.ui.layout_state.is_dragging_tree_splitter && width > 0 {
            let mut new_pos = x as f32 / width as f32;
            new_pos = new_pos.clamp(0.1, 0.5); // Limit free view to 50% max for sanity
            state.ui.layout_state.tree_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Pane Resize
        if state.ui.layout_state.is_dragging_pane_splitter && content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / content_width as f32;
            new_pos = new_pos.clamp(0.1, 0.9);
            state.ui.layout_state.pane_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }
    }
}
