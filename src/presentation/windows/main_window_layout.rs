use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IDC_SIZEWE, LoadCursorW, SetCursor};

pub struct MainWindowLayout;

impl MainWindowLayout {
    pub unsafe fn layout(_window: HWND, state: &mut WindowState, width: i32, height: i32) {
        // --- Header Layout Parameters (2px consistency) ---
        let top_margin = 2;
        let side_margin = 2;
        let ab_box_height = 30;
        let bridge_margin = 6;
        let tb_box_height = 32;
        let bottom_margin = 6;

        let total_header_height =
            top_margin + ab_box_height + bridge_margin + tb_box_height + bottom_margin; // 59px
        // --------------------------------------------------

        // 1. Address Bar (Row 1)
        if let Some(ab) = &state.address_bar {
            // Height for ComboBox includes dropdown list
            ab.resize(
                side_margin,
                top_margin,
                width - side_margin * 2,
                ab_box_height * 10,
            );
        }

        // 2. Toolbar (Row 2)
        if let Some(tb) = &mut state.toolbar {
            let tb_y = top_margin + ab_box_height + bridge_margin; // 2 + 26 + 2 = 30
            tb.resize(side_margin, tb_y, width - side_margin * 2, tb_box_height);
        }

        let sb_height = 30;
        let tree_width = if state.show_tree_view {
            (width as f32 * state.tree_splitter_pos) as i32
        } else {
            0
        };

        // 3. Status Bar
        if let Some(sb) = &state.status_bar {
            sb.resize(width, sb_height, height - sb_height);
        }

        // Content Area (ListView/TreeView)
        let gap = 2;
        let list_y = total_header_height; // 58
        let list_height = if height > total_header_height + sb_height {
            height - total_header_height - sb_height
        } else {
            0
        };

        if let Some(tv) = &state.tree_view {
            tv.set_visible(state.show_tree_view);
            if state.show_tree_view {
                tv.resize(0, list_y, tree_width, list_height);
            }
        }

        // List View Content Area
        let content_x = tree_width + gap;
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        let pane_count = state.panes.len();
        if pane_count == 1 {
            if let Some(lv) = &state.panes[0].list_view {
                lv.resize(content_x, list_y, content_width, list_height);
            }
        } else if pane_count == 2 {
            let split_x_rel = (state.splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            // Left Pane (Pane 0)
            if let Some(lv) = &state.panes[0].list_view {
                lv.resize(content_x, list_y, split_x_rel - gap, list_height);
            }
            // Right Pane (Pane 1)
            if let Some(lv) = &state.panes[1].list_view {
                lv.resize(
                    split_x_abs + gap,
                    list_y,
                    content_width - split_x_rel - gap,
                    list_height,
                );
            }
        }
    }

    pub unsafe fn handle_lbutton_down(
        window: HWND,
        state: &mut WindowState,
        x: i32,
        _y: i32,
    ) -> bool {
        let count = state.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let gap = 2;

        let tree_width = if state.show_tree_view {
            (width as f32 * state.tree_splitter_pos) as i32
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
        if state.show_tree_view && (x - tree_width).abs() < 5 {
            state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_rel = (state.splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            if (x - split_x_abs).abs() < 5 {
                state.is_dragging_splitter = true;
                unsafe {
                    SetCapture(window);
                }
                return true;
            }
        }
        false
    }

    pub unsafe fn handle_lbutton_up(_window: HWND, state: &mut WindowState) {
        let mut released = false;
        if state.is_dragging_splitter {
            state.is_dragging_splitter = false;
            released = true;
        }
        if state.is_dragging_tree_splitter {
            state.is_dragging_tree_splitter = false;
            released = true;
        }

        if released {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    pub unsafe fn handle_mouse_move(window: HWND, state: &mut WindowState, x: i32, _y: i32) {
        let count = state.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let gap = 2;

        let tree_width = if state.show_tree_view {
            (width as f32 * state.tree_splitter_pos) as i32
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
            (state.splitter_pos * content_width as f32) as i32
        } else {
            0
        };
        let split_x_abs = content_x + split_x_rel;

        // Cursor change logic
        let near_tree_split = state.show_tree_view && (x - tree_width).abs() < 5;
        let near_pane_split = count == 2 && (x - split_x_abs).abs() < 5;

        if state.is_dragging_splitter
            || state.is_dragging_tree_splitter
            || near_tree_split
            || near_pane_split
        {
            unsafe {
                let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                SetCursor(Some(cursor));
            }
        }

        // Handle Tree Resize
        if state.is_dragging_tree_splitter && width > 0 {
            let mut new_pos = x as f32 / width as f32;
            new_pos = new_pos.clamp(0.1, 0.5); // Limit free view to 50% max for sanity
            state.tree_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Pane Resize
        if state.is_dragging_splitter && content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / content_width as f32;
            new_pos = new_pos.clamp(0.1, 0.9);
            state.splitter_pos = new_pos;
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
