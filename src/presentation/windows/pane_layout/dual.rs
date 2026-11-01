use crate::presentation::constants::layout;
use crate::presentation::windows::pane_layout::PaneLayoutStrategy;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::UI::WindowsAndMessaging::{DeferWindowPos, HDWP, SWP_NOACTIVATE, SWP_NOZORDER};

pub struct DualPaneLayout;

impl PaneLayoutStrategy for DualPaneLayout {
    unsafe fn layout(
        &self,
        hdwp: &mut HDWP,
        state: &mut WindowState,
        content_x: i32,
        content_width: i32,
        list_y: i32,
        list_height: i32,
    ) {
        let theme = &state.ui.theme_state.theme;
        let tab_height = theme.scale(layout::TAB_CONTROL_HEIGHT);
        let gap = theme.scale(layout::SIDE_MARGIN);

        let split_x_rel = (state.ui.layout_state.pane_splitter_pos * content_width as f32) as i32;
        let split_x_abs = content_x + split_x_rel;

        // Left Pane (Pane 0)
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(0) {
            let w = split_x_rel - gap;
            if let Some(tc) = &pane.tab_control {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        tc.get_handle(),
                        None,
                        content_x,
                        list_y,
                        w,
                        tab_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .unwrap_or(*hdwp);
            }
            for handle in content_handles(pane) {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        handle,
                        None,
                        content_x,
                        list_y + tab_height,
                        w,
                        list_height - tab_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .unwrap_or(*hdwp);
            }
        }

        // Right Pane (Pane 1)
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(1) {
            let x = split_x_abs + gap;
            let w = content_width - split_x_rel - gap;
            if let Some(tc) = &pane.tab_control {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        tc.get_handle(),
                        None,
                        x,
                        list_y,
                        w,
                        tab_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .unwrap_or(*hdwp);
            }
            for handle in content_handles(pane) {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        handle,
                        None,
                        x,
                        list_y + tab_height,
                        w,
                        list_height - tab_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .unwrap_or(*hdwp);
            }
        }
    }
}

/// The windows that occupy a pane's content area (the item list view and the home view, #681).
///
/// The two overlap in the **same rectangle**, and `HomeController` switches which one is shown by
/// toggling visibility. If the position of the hidden side were left alone, it would appear at a
/// stale rectangle the moment it is switched to visible, so the position is always given to both.
pub(super) fn content_handles(
    pane: &crate::presentation::components::pane::Pane,
) -> Vec<windows::Win32::Foundation::HWND> {
    let mut handles = Vec::with_capacity(2);
    if let Some(lv) = &pane.active_tab().list_view {
        handles.push(lv.get_handle());
    }
    if let Some(hv) = &pane.home_view {
        handles.push(hv.handle());
    }
    handles
}
