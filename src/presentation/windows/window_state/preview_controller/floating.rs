//! Floating display of the side pane (#1443).
//!
//! Opening and closing the container ([`PreviewWindow`]) and re-parenting the host
//! (`ui_components.preview_host`) are gathered here in one place. **Whether it should be shown**
//! is decided by a single expression — `preview_visible` and `preview_floating` and the host
//! having been created ([`PreviewController::sync_window`]). Every entry point for opening and
//! closing (`F3`, the Details pane command, `×`, `Esc` inside the floating window,
//! `toggle-preview-window`, restoration at startup) only rewrites the state and then calls this;
//! none of them creates or destroys the container directly.

use super::PreviewController;
use crate::presentation::components::preview_window::{
    PreviewWindow, caption_on_screen, resolve_bounds,
};
use crate::presentation::windows::main_window::app_message::PreviewWindowEvent;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};

impl PreviewController {
    /// Switches the side pane between the floating window and the right dock
    /// (`IDM_VIEW_PREVIEW_WINDOW`).
    ///
    /// When it is closed, it opens as a floating window (the tab shown stays as it was when it was
    /// closed). When it is open, only the container is swapped and the content is not rebuilt (the
    /// same host is re-parented, so the image zoom, the search and the body's scroll position also
    /// remain as they were).
    pub fn toggle_window(state: &mut WindowState, window: HWND) {
        if !state.ui.layout_state.preview_visible {
            state.ui.layout_state.preview_floating = true;
            let tab = state.ui.layout_state.side_pane_tab;
            Self::show(state, window, tab);
            return;
        }
        state.ui.layout_state.preview_floating = !state.ui.layout_state.preview_floating;
        Self::sync_window(state, window);
        Self::relayout(state, window);
    }

    /// Toggles whether the floating window is always on top (`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`).
    /// The setting changes even while it is closed and takes effect the next time it opens.
    pub fn toggle_window_topmost(state: &mut WindowState) {
        let topmost = !state.ui.layout_state.preview_window_topmost;
        state.ui.layout_state.preview_window_topmost = topmost;
        if let Some(w) = state.ui.ui_components.preview_window.as_ref() {
            w.set_topmost(topmost);
        }
    }

    /// Closes the floating window (`×`, and `Esc` inside the floating window). **This is not a
    /// toggle**: if it is already closed nothing happens, and even while the Details tab is shown
    /// it does not turn into a tab switch (`F3`'s [`super::side_pane_command`] "switches if the tab
    /// is not the one being shown", so routing `×` there would not close it).
    pub fn close_window(state: &mut WindowState, window: HWND) {
        if state.ui.layout_state.preview_visible && state.ui.layout_state.preview_floating {
            Self::hide(state, window);
        }
    }

    /// Notifications from the floating window (`AppMessage::PreviewWindow`).
    pub fn on_window_event(state: &mut WindowState, window: HWND, event: PreviewWindowEvent) {
        match event {
            PreviewWindowEvent::Close => Self::close_window(state, window),
            PreviewWindowEvent::DpiChanged => {
                let dpi = Self::host_dpi(state, window);
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.update_dpi(dpi);
                }
            }
            // The main window appeared (startup, or return from the tray). Opening was waiting
            // while the main window was not visible, so open it here, and show again a floating
            // window that was hidden by the move to the tray.
            PreviewWindowEvent::OwnerShown => {
                let had_window = state.ui.ui_components.preview_window.is_some();
                Self::sync_window(state, window);
                match state.ui.ui_components.preview_window.as_ref() {
                    Some(w) if had_window => w.show(),
                    // It could not be opened (it fell back to the right dock) or it was just
                    // opened. Either way the width of the dock changes.
                    _ => Self::relayout(state, window),
                }
            }
        }
    }

    /// The DPI to hand to the host. Inside the floating window it is the floating window's
    /// monitor; in the right dock it is the main window's.
    ///
    /// `LayoutController::apply_theme_all` (which the main window's `WM_DPICHANGED` also goes
    /// through) calls this. If the main window's DPI were handed out unconditionally, moving only
    /// the main window to another monitor would shrink/grow the text inside the floating window.
    pub(crate) fn host_dpi(state: &WindowState, window: HWND) -> u32 {
        match state.ui.ui_components.preview_window.as_ref() {
            Some(w) => w.dpi(),
            None => unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(window) }.max(96),
        }
    }

    /// Notes the target name to show in the floating window's caption, and applies it if the
    /// window is showing.
    pub(super) fn set_window_title(state: &mut WindowState, title: String) {
        if let Some(w) = state.ui.ui_components.preview_window.as_ref() {
            w.set_title(&title);
        }
        state.ui.layout_state.preview_window_title = title;
    }

    /// Makes the presence of the floating window match the state. Every open/close entry point
    /// rewrites the state and then calls this.
    pub(super) fn sync_window(state: &mut WindowState, window: HWND) {
        let want = state.ui.layout_state.preview_visible
            && state.ui.layout_state.preview_floating
            && state.ui.ui_components.preview_host.is_some();
        let has = state.ui.ui_components.preview_window.is_some();
        if want && !has {
            Self::open_window(state, window);
        } else if !want && has {
            Self::dismiss_window(state, window);
        }
    }

    /// Creates the floating window and re-parents the host. If it cannot be created, it falls back
    /// to the right dock (leaving `preview_floating` set with no container would give the dock a
    /// width of 0 and no floating window, so nothing would be visible).
    ///
    /// **It does not open while the main window is not visible** (`WM_CREATE` during startup,
    /// `--tray` startup, while stored in the tray). A window with an owner does not follow the
    /// owner's being hidden, so opening here would put only the floating window on screen. Also,
    /// the main window's rectangle and DPI at the time of `WM_CREATE` are the values from before
    /// the placement is restored, so the default position (the center of the main window) would be
    /// off. It comes back here when the main window appears (`PreviewWindowEvent::OwnerShown`).
    fn open_window(state: &mut WindowState, window: HWND) {
        if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }.as_bool() {
            return;
        }
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(window) }.max(96);
        let owner = Self::owner_rect(window);
        let bounds = resolve_bounds(
            state.ui.layout_state.preview_window_bounds,
            owner,
            dpi,
            |r| caption_on_screen(r, dpi),
        );
        let topmost = state.ui.layout_state.preview_window_topmost;
        let dark = state.ui.theme_state.theme.is_dark();
        let Some(host) = state.ui.ui_components.preview_host.as_mut() else {
            return;
        };
        // If the host is re-parented while the body in the right dock has focus, the focus is left
        // behind inside a floating window that is not active (it is shown with `SW_SHOWNA`, so
        // the floating window does not become active). Return it to the list after opening.
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let had_focus = host.focus_kind(focus).is_some();
        match PreviewWindow::create(window, host, bounds, topmost, dark) {
            Ok(w) => {
                w.set_title(&state.ui.layout_state.preview_window_title);
                state.ui.ui_components.preview_window = Some(w);
                if had_focus {
                    crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                        state,
                    );
                }
            }
            Err(e) => {
                // With only a log, the user would see it as "pressing it changes nothing".
                log::warn!("Cannot open the floating preview, so returning to the right dock: {e}");
                state.ui.layout_state.preview_floating = false;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(
                        crate::presentation::components::toast_notification::ToastOptions::warning(
                            crate::fl!("toast-preview-window-open-failed"),
                        ),
                    );
                }
            }
        }
    }

    /// Closes the floating window and returns the host to the main window (the right dock). What
    /// is displayed is decided by the `relayout` that follows.
    ///
    /// **If the focus was inside the floating window, return it to the list.** When the floating
    /// window is destroyed, Windows activates the owner, but the focus stays on the host it was
    /// returned to (which is hidden) or on no window at all, and keys do not arrive until the next
    /// click somewhere (the same reason `MainWindowLayout::layout` takes the focus over when it
    /// hides the right dock).
    fn dismiss_window(state: &mut WindowState, window: HWND) {
        let Some(w) = state.ui.ui_components.preview_window.take() else {
            return;
        };
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let had_focus = focus == w.hwnd()
            || state
                .ui
                .ui_components
                .preview_host
                .as_ref()
                .is_some_and(|h| h.focus_kind(focus).is_some());
        if let Some(bounds) = w.bounds() {
            state.ui.layout_state.preview_window_bounds = Some(bounds);
        }
        // The drop destroys the window, and `WM_DESTROY` returns the host to the main window and
        // hides it. Re-attaching it as docked here is to align the splitter's flag (`docked`) and
        // the visibility flag with the actual state.
        drop(w);
        let dpi = Self::host_dpi(state, window);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_parent(window, true);
            host.set_visible(false);
            host.update_dpi(dpi);
        }
        if had_focus {
            crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                state,
            );
        }
    }

    /// The main window's window rectangle. It is not used while minimized, because the position
    /// becomes `(-32000, -32000)`.
    fn owner_rect(window: HWND) -> Option<RECT> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
        if window.is_invalid() || unsafe { IsIconic(window) }.as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(window, &mut rect) }
            .is_ok()
            .then_some(rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::SidePaneTab;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;

    fn null() -> HWND {
        HWND::default()
    }

    #[test]
    fn toggling_the_window_while_hidden_opens_the_preview_floating() {
        let mut state = create_test_state();
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(state.ui.layout_state.preview_floating);
        // The tab shown stays as it was when closed (it is not switched back to Preview).
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
    }

    #[test]
    fn toggling_the_window_while_open_keeps_the_preview_open() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(state.ui.layout_state.preview_floating);
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(!state.ui.layout_state.preview_floating);
    }

    /// Two `×` notifications arriving do not reopen it (the P2 in #40 happened because a toggle
    /// was being dispatched).
    #[test]
    fn closing_the_preview_window_twice_stays_closed() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        state.ui.layout_state.preview_floating = true;
        PreviewController::on_window_event(&mut state, null(), PreviewWindowEvent::Close);
        PreviewController::on_window_event(&mut state, null(), PreviewWindowEvent::Close);
        assert!(!state.ui.layout_state.preview_visible);
        // The choice of container is kept (the next `F3` opens it as a floating window).
        assert!(state.ui.layout_state.preview_floating);
    }

    /// Pressing `×` on the Details tab also closes it (routing it to `F3`'s rule would turn it into
    /// a switch to the Preview tab).
    #[test]
    fn closing_the_preview_window_on_the_details_tab_does_not_switch_tabs() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        state.ui.layout_state.preview_floating = true;
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        PreviewController::close_window(&mut state, null());
        assert!(!state.ui.layout_state.preview_visible);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
    }

    /// A "close" while it is shown in the right dock is not a notification from the floating
    /// window, so nothing happens.
    #[test]
    fn a_stale_close_does_not_hide_the_docked_pane() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        PreviewController::close_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
    }

    #[test]
    fn the_topmost_toggle_flips_the_setting_even_while_closed() {
        let mut state = create_test_state();
        assert!(state.ui.layout_state.preview_window_topmost);
        PreviewController::toggle_window_topmost(&mut state);
        assert!(!state.ui.layout_state.preview_window_topmost);
    }
}
