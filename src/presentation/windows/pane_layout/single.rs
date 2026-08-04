use super::PaneLayoutStrategy;
use crate::presentation::constants::layout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::UI::WindowsAndMessaging::{DeferWindowPos, HDWP, SWP_NOACTIVATE, SWP_NOZORDER};

pub struct SinglePaneLayout;

impl PaneLayoutStrategy for SinglePaneLayout {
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

        if let Some(pane) = state.ui.pane_manager.panes.get_mut(0) {
            if let Some(tc) = &pane.tab_control {
                unsafe {
                    *hdwp = DeferWindowPos(
                        *hdwp,
                        tc.get_handle(),
                        None,
                        content_x,
                        list_y,
                        content_width,
                        tab_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp);
                }
            }
            // ホームビュー（#681）は一覧ビューと**同じ矩形**へ置く。どちらを見せるかは
            // `HomeController` が可視で切り替えるので、位置は常に両方へ与えておく
            // （非表示のときに位置を放置すると、表示へ切り替えた瞬間に古い矩形で出る）。
            let content_rect = (
                content_x,
                list_y + tab_height,
                content_width,
                list_height - tab_height,
            );
            for handle in super::dual::content_handles(pane) {
                unsafe {
                    *hdwp = DeferWindowPos(
                        *hdwp,
                        handle,
                        None,
                        content_rect.0,
                        content_rect.1,
                        content_rect.2,
                        content_rect.3,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp);
                }
            }
        }
    }
}
