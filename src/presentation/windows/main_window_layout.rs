use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, LoadCursorW, SetCursor, IDC_SIZEWE,
};

pub struct MainWindowLayout;

impl MainWindowLayout {
    pub unsafe fn handle_wm_size(state: &mut WindowState, window: HWND) -> LRESULT {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }

        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let top_bar_height = 25;

        // Layout:
        // 1. Address Bar (Top)
        // 2. Toolbar & DriveBar (Below Address Bar)
        // 3. Status Bar (Bottom)
        // 4. ListView (Remaining area)

        let ab_height = top_bar_height;
        let toolbar_height = top_bar_height;

        // Status Bar
        let mut sb_height = 0;
        if let Some(sb) = &state.status_bar {
            sb_height = sb.get_height();
            sb.resize(width, sb_height, height - sb_height);
        }

        // 1. Address Bar
        if let Some(ab) = &state.address_bar {
            // Pass a larger height to accommodate the dropdown list
            ab.resize(0, 0, width, ab_height * 10);
        }

        // 2. Toolbar + DriveBar (DriveBar left, Toolbar right) included in Toolbar
        if let Some(tb) = &state.toolbar {
            tb.resize(0, ab_height, width, toolbar_height);
        }

        // 3. ListView (Split Views)
        let list_y = ab_height + toolbar_height;
        let list_height = if height > list_y + sb_height {
            height - list_y - sb_height
        } else {
            0
        };

        let pane_count = state.panes.len();
        if pane_count == 1 {
            if let Some(lv) = &state.panes[0].list_view {
                lv.resize(0, list_y, width, list_height);
            }
        } else if pane_count == 2 {
            let split_x = (state.splitter_pos * width as f32) as i32;
            // Padding/Gap could be managed here
            let gap = 2;

            // Left Pane
            if let Some(lv) = &state.panes[0].list_view {
                lv.resize(0, list_y, split_x - gap, list_height);
            }
            // Right Pane
            if let Some(lv) = &state.panes[1].list_view {
                lv.resize(split_x + gap, list_y, width - split_x - gap, list_height);
            }
        }
        LRESULT(0)
    }

    pub unsafe fn handle_splitter_lbuttondown(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) {
        let x = (lparam.0 & 0xFFFF) as i32;
        let _y = ((lparam.0 >> 16) & 0xFFFF) as i32;
        let count = state.panes.len();

        if count == 2 {
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut rect);
            }
            let width = rect.right - rect.left;
            let split_x = (state.splitter_pos * width as f32) as i32;

            if (x - split_x).abs() < 5 {
                state.is_dragging_splitter = true;
                unsafe {
                    SetCapture(window);
                }
            }
        }
    }

    pub unsafe fn handle_splitter_lbuttonup(state: &mut WindowState) {
        if state.is_dragging_splitter {
            state.is_dragging_splitter = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    pub unsafe fn handle_splitter_mousemove(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) {
        let x = (lparam.0 & 0xFFFF) as i32;
        let count = state.panes.len();

        if count == 2 {
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut rect);
            }
            let width = rect.right - rect.left;

            // Cursor change logic
            let split_x = (state.splitter_pos * width as f32) as i32;
            if state.is_dragging_splitter || (x - split_x).abs() < 5 {
                unsafe {
                    let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                    SetCursor(cursor);
                }
            }

            if state.is_dragging_splitter && width > 0 {
                let mut new_pos = x as f32 / width as f32;
                // Clamp
                new_pos = new_pos.clamp(0.1, 0.9);

                state.splitter_pos = new_pos;

                // Update layout directly to avoid flicker
                unsafe {
                    Self::handle_wm_size(state, window);
                }
            }
        }
    }
}
