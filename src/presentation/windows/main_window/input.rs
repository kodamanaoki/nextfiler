use crate::presentation::components::menu;
use crate::presentation::windows::main_window_actions::MainWindowActions;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemServices::{
    APPCOMMAND_BROWSER_BACKWARD, APPCOMMAND_BROWSER_FORWARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FAPPCOMMAND_MASK, WM_APPCOMMAND, WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE,
};

/// Extracts the id of a history-navigation command from the `lparam` of `WM_APPCOMMAND` (#900).
/// Application commands that do not match (volume, media, …) return `None` and are passed on to
/// `DefWindowProc`.
///
/// `GET_APPCOMMAND_LPARAM` is a C macro and does not exist in the `windows` crate, so the same
/// computation (dropping the source bits [`FAPPCOMMAND_MASK`] from the `HIWORD`) is done here. The
/// source (mouse / keyboard / OEM) is not distinguished: the same command arrives not only from
/// the side buttons of the mouse but also from the browser keys of the keyboard.
fn history_command_from_appcommand(lparam: LPARAM) -> Option<usize> {
    let cmd = ((lparam.0 >> 16) as u32) & 0xFFFF & !FAPPCOMMAND_MASK;
    if cmd == APPCOMMAND_BROWSER_BACKWARD.0 {
        Some(menu::IDM_NAV_BACK)
    } else if cmd == APPCOMMAND_BROWSER_FORWARD.0 {
        Some(menu::IDM_NAV_FORWARD)
    } else {
        None
    }
}

/// # Safety
///
/// This function is unsafe because it handles Win32 input messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    if state_ptr.is_null() {
        return None;
    }

    // The borrow is made **per arm** (#1725). If one were made here and handed out, the arm that
    // runs the popup's modal loop (`WM_CONTEXTMENU`) would keep it alive too, and it would overlap
    // the `&mut WindowState` that the re-entered `wnd_proc` makes from the same pointer. It has
    // the same form as `TreeExpandComplete` in `app_messages.rs`.
    match msg {
        WM_LBUTTONDOWN => {
            let state = unsafe { &mut *state_ptr };
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if unsafe { MainWindowLayout::handle_lbutton_down(hwnd, state, x, y) } {
                if let Some(lv) = &state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index()]
                .active_tab()
                .list_view
                {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                }
                Some(LRESULT(0))
            } else {
                None
            }
        }
        WM_LBUTTONUP => {
            unsafe { MainWindowLayout::handle_lbutton_up(hwnd, &mut *state_ptr) };
            None
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            unsafe { MainWindowLayout::handle_mouse_move(hwnd, &mut *state_ptr, x, y) };
            None
        }
        WM_MBUTTONUP => {
            Some(unsafe { MainWindowActions::handle_wm_mbutton_up(&mut *state_ptr, hwnd, lparam) })
        }
        // This runs the popup's modal loop, so no `state` is made (#1725). The handler fetches it
        // again from `GWLP_USERDATA` and splits the borrow into "before opening / while the menu
        // is open / after it closes".
        WM_CONTEXTMENU => {
            Some(unsafe { MainWindowActions::handle_wm_context_menu(hwnd, wparam, lparam) })
        }
        // History navigation with the mouse back / forward buttons (XBUTTON1 / XBUTTON2) (#900).
        //
        // `WM_XBUTTONUP` is not handled. The child that has focus at the press (list / tree /
        // Omnibar) receives it first, so this waits instead for the `WM_APPCOMMAND` that the
        // child's `DefWindowProc` generates. `DefWindowProc` sends `WM_APPCOMMAND` up to the
        // parent, so it arrives here wherever the focus is. Handling both would act twice, but
        // only when the button is pressed over the main window.
        //
        // With two panes, the target is **the active pane, not the pane under the cursor**.
        // `wparam` holds the originating window, so the opposite pane could be targeted, but when
        // the same command is run from the palette (#42) or the keyboard (#1037) the only target
        // is the active pane, and a target that changes with the entry point is harder to
        // understand. The breadcrumbs and the tab highlight also point at the active pane.
        WM_APPCOMMAND => history_command_from_appcommand(lparam).map(|id| {
            unsafe {
                crate::presentation::command_handler::CommandHandler::handle(
                    hwnd,
                    &mut *state_ptr,
                    WPARAM(id),
                    LPARAM(0),
                )
            };
            // Handled, so return TRUE (do not pass it to `DefWindowProc`, which would resend it
            // to the shell).
            LRESULT(1)
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the `lparam` of `WM_APPCOMMAND`. The high word holds the source bits and the command.
    fn appcommand_lparam(cmd: u32, device: u32) -> LPARAM {
        LPARAM((((cmd | device) as isize) << 16) | 0x1234)
    }

    #[test]
    fn mouse_side_buttons_map_to_history_commands() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_MOUSE;
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_BACKWARD.0,
                FAPPCOMMAND_MOUSE
            )),
            Some(menu::IDM_NAV_BACK)
        );
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_FORWARD.0,
                FAPPCOMMAND_MOUSE
            )),
            Some(menu::IDM_NAV_FORWARD)
        );
    }

    /// The source is not distinguished. A browser key of the keyboard (`FAPPCOMMAND_KEY`) gives
    /// the same id.
    #[test]
    fn keyboard_browser_keys_map_to_the_same_commands() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_KEY;
        assert_eq!(
            history_command_from_appcommand(appcommand_lparam(
                APPCOMMAND_BROWSER_BACKWARD.0,
                FAPPCOMMAND_KEY
            )),
            Some(menu::IDM_NAV_BACK)
        );
    }

    /// Unrelated application commands such as volume and media are not swallowed (they are
    /// passed on to `DefWindowProc`).
    #[test]
    fn unrelated_appcommands_are_not_consumed() {
        use windows::Win32::System::SystemServices::{
            APPCOMMAND_BROWSER_REFRESH, APPCOMMAND_VOLUME_UP,
        };
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_KEY;
        for cmd in [APPCOMMAND_VOLUME_UP.0, APPCOMMAND_BROWSER_REFRESH.0] {
            assert_eq!(
                history_command_from_appcommand(appcommand_lparam(cmd, FAPPCOMMAND_KEY)),
                None
            );
        }
    }

    /// The low word (key state / coordinates) does not mix into the decision.
    #[test]
    fn low_word_is_ignored() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_MOUSE;
        let with_low_bits =
            LPARAM((((APPCOMMAND_BROWSER_BACKWARD.0 | FAPPCOMMAND_MOUSE) as isize) << 16) | 0xFFFF);
        assert_eq!(
            history_command_from_appcommand(with_low_bits),
            Some(menu::IDM_NAV_BACK)
        );
    }
}
