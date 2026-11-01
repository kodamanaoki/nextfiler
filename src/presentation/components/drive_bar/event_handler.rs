//! The mouse and keyboard handling and the dropdown of the DriveBar (#832).
//!
//! Clicking the field (or Down arrow / F4 / Space / Enter) opens the popup menu of the drive
//! list. When an item is chosen, the selection is updated and the same
//! `WM_COMMAND(id, CBN_SELCHANGE)` as the system COMBOBOX is sent to the parent, which joins the
//! existing navigation route (`control.rs`). Display synchronization
//! (`select_drive_from_path` etc.) does not send this notification.

use super::capacity;
use super::state::DriveBarState;
use crate::presentation::components::menu_builder::MenuBuilder;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_F4, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GA_ROOT, GetAncestor,
    GetClientRect, GetDlgCtrlID, GetParent, SendMessageW, WM_COMMAND,
};

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// The WM_MOUSEMOVE handler. Sets the hover and subscribes to the leave notification.
pub(crate) unsafe fn handle_mouse_move(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if state.set_hover(window, true) {
            // Re-fetch the free space at the start of a hover (#881). It is only fired off
            // without waiting, so nothing stutters even when the mouse just passes over the
            // island. The display uses the cache (the result of the previous query).
            capacity::refresh_tooltip(state, window, true);
        }
        if !state.tracking_mouse.get() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.tracking_mouse.set(true);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// The WM_MOUSELEAVE handler. Clears the hover.
pub(crate) unsafe fn handle_mouse_leave(state: &DriveBarState, window: HWND) -> LRESULT {
    state.set_hover(window, false);
    state.tracking_mouse.set(false);
    LRESULT(0)
}

/// The frame-by-frame advance (`WM_TIMER`) of the hover fade (#682).
pub(crate) fn on_hover_fade_tick(state: &DriveBarState, window: HWND) -> LRESULT {
    state.tick_hover(window);
    LRESULT(0)
}

/// The WM_LBUTTONDOWN handler. Takes the focus and opens the dropdown.
pub(crate) unsafe fn handle_lbutton_down(state: &DriveBarState, window: HWND) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
        open_dropdown(state, window);
        LRESULT(0)
    }
}

/// The items of the right-click menu (#1495 / #1414 / #1378).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DriveBarAction {
    /// Unmounting a `subst` drive. The letter (uppercase).
    Unmount(char),
    /// Disconnecting a network drive (#1378). The letter (uppercase).
    DisconnectNetwork(char),
    /// Safe removal. The drive root (`E:\`).
    Eject(String),
}

/// Returns, in menu order, the items to show for the selected drive that the bar is displaying.
///
/// A `subst` drive gets **only unmount** (even if the real entity behind it is removable, eject
/// is not offered; the same as the tree). A network drive gets **only disconnect** (#1378). If
/// it is neither, the result is empty (no menu is shown). `drives` is in the form of the source
/// `list_drives()` (`"E:\"`). `is_ejectable` / `is_subst` / `is_network` are checks passed by
/// the caller (ones that involve no I/O / return immediately) and may be called from the UI
/// thread.
pub(crate) fn context_actions(
    drives: &[String],
    selected: Option<usize>,
    is_ejectable: impl Fn(char) -> bool,
    is_subst: impl Fn(char) -> bool,
    is_network: impl Fn(char) -> bool,
) -> Vec<DriveBarAction> {
    let Some(drive) = selected.and_then(|i| drives.get(i)) else {
        return Vec::new();
    };
    let mut chars = drive.chars();
    let Some(letter) = chars.next().map(|c| c.to_ascii_uppercase()) else {
        return Vec::new();
    };
    if !letter.is_ascii_alphabetic() || chars.next() != Some(':') {
        return Vec::new();
    }
    if is_subst(letter) {
        vec![DriveBarAction::Unmount(letter)]
    } else if is_network(letter) {
        vec![DriveBarAction::DisconnectNetwork(letter)]
    } else if is_ejectable(letter) {
        vec![DriveBarAction::Eject(format!("{letter}:\\"))]
    } else {
        Vec::new()
    }
}

/// The WM_CONTEXTMENU handler (#1495 / #1414). For the selected drive that the bar is
/// displaying, it shows a popup of the items decided by [`context_actions`] ("Unmount Drive"
/// for `subst`, "Safely Remove Drive" if removable), and when one is chosen it posts
/// `UnmountDriveRequested` / `EjectDriveRequested` to the top-level window (this is a child
/// window without a `WindowState`, so it is handed over with `post`).
///
/// When there is no item to show or nothing is selected, nothing is shown and it is swallowed
/// with `LRESULT(0)`. Passing it on to `DefWindowProc` would forward it to the parent (the main
/// window), but that has no menu for a right-click on the bar (a hit anywhere other than the
/// tree shows nothing), so the result is the same either way.
pub(crate) unsafe fn handle_context_menu(
    state: &DriveBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let actions = {
            let drives = state.drives.borrow();
            context_actions(
                &drives,
                state.selected.get(),
                crate::application::removable_drives::is_ejectable_drive,
                |letter| crate::infrastructure::dos_device::subst_target(letter).is_some(),
                |letter| {
                    crate::infrastructure::network_drive::drive_connection(letter).is_network()
                },
            )
        };
        if actions.is_empty() {
            return LRESULT(0);
        }
        let Ok(mut builder) = MenuBuilder::new_popup() else {
            return LRESULT(0);
        };
        if let Some(style) = state.menu_style.get() {
            builder = builder.with_style(style);
        }
        // Item ids start at 1 in display order (0 means "cancel").
        for (i, action) in actions.iter().enumerate() {
            let label = match action {
                DriveBarAction::Unmount(_) => crate::fl!("menu-unmount-drive"),
                DriveBarAction::DisconnectNetwork(_) => crate::fl!("menu-disconnect-network-drive"),
                DriveBarAction::Eject(_) => crate::fl!("menu-eject-drive"),
            };
            builder = builder.add_item(i + 1, &label);
        }

        // A mouse-originated one uses the point that was clicked (screen coordinates). A
        // keyboard-originated one (Shift+F10 / the Application key) arrives as (-1, -1), with no
        // place that was clicked, so show it at the bottom-left of the bar, the same as
        // `open_dropdown`.
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        let (px, py) = if x == -1 && y == -1 {
            let mut rc = RECT::default();
            let _ = GetClientRect(window, &mut rc);
            let mut pt = POINT {
                x: rc.left,
                y: rc.bottom,
            };
            let _ = ClientToScreen(window, &mut pt);
            (pt.x, pt.y)
        } else {
            (x, y)
        };

        let cmd =
            crate::presentation::windows::window_state::popup_host::open(builder, window, (px, py));
        let chosen = cmd.checked_sub(1).and_then(|i| actions.into_iter().nth(i));
        if let Some(action) = chosen {
            let top = GetAncestor(window, GA_ROOT);
            if !top.0.is_null() {
                use crate::presentation::windows::main_window::app_message::{
                    AppMessage, post_app_message,
                };
                let message = match action {
                    DriveBarAction::Unmount(letter) => AppMessage::UnmountDriveRequested { letter },
                    DriveBarAction::DisconnectNetwork(letter) => {
                        AppMessage::DisconnectNetworkDriveRequested {
                            letter,
                            force: false,
                            expected: None,
                        }
                    }
                    DriveBarAction::Eject(drive_root) => AppMessage::EjectDriveRequested {
                        drive: std::path::PathBuf::from(drive_root),
                    },
                };
                post_app_message(top, message);
            }
        }
        LRESULT(0)
    }
}

/// The WM_GETDLGCODE handler. Declares that the arrows and Space/Enter are handled by itself.
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// The WM_KEYDOWN handler. Opens the dropdown with Down arrow / F4 / Space / Enter.
pub(crate) unsafe fn handle_key_down(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let vkey = wparam.0 as u16;
    if vkey == VK_DOWN.0 || vkey == VK_F4.0 || vkey == VK_SPACE.0 || vkey == VK_RETURN.0 {
        unsafe { open_dropdown(state, window) };
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}

/// The WM_SETFOCUS handler. Shows the focus frame.
pub(crate) unsafe fn handle_set_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(true);
    invalidate(window);
    LRESULT(0)
}

/// The WM_KILLFOCUS handler. Hides the focus frame.
pub(crate) unsafe fn handle_kill_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(false);
    invalidate(window);
    LRESULT(0)
}

/// Shows the popup menu of the drive list directly below the island, reflects the selection and
/// notifies the parent.
///
/// The popup (the self-drawn `popup_menu`, #853; if that cannot be used — style not set or
/// creation failed — it falls back to the OS standard menu) returns the selected ID
/// synchronously on either route and does not send `WM_COMMAND` automatically (see
/// `MenuBuilder::show_popup`). Here we build `CBN_SELCHANGE` ourselves and send it to the
/// parent, making it navigate by the same route as the system COMBOBOX.
unsafe fn open_dropdown(state: &DriveBarState, window: HWND) {
    unsafe {
        let drives = state.drives.borrow().clone();
        if drives.is_empty() {
            return;
        }
        let Ok(mut builder) = MenuBuilder::new_popup() else {
            return;
        };
        if let Some(style) = state.menu_style.get() {
            builder = builder.with_style(style);
        }
        let selected = state.selected.get();
        // Show the free space of each drive alongside (#881). The queries are issued to a
        // background thread, and we wait only for the time limit and use what made it in time
        // (see the module comment of `capacity`. On a real machine a network drive takes 5.8
        // seconds when cold, and running it synchronously would freeze the app here).
        let caps = capacity::probe(&drives, &state.capacities, capacity::PROBE_BUDGET);
        let labels: Vec<String> = drives
            .iter()
            .map(|d| capacity::menu_item_text(d, capacity::capacity_text(&caps, d).as_deref()))
            .collect();

        // Item IDs start at 1 because 0 is used for "cancel".
        for (i, label) in labels.iter().enumerate() {
            builder = builder.add_check_item(i + 1, label, selected == Some(i), true);
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(window, &mut rc);
        let mut origin = POINT::default();
        let _ = ClientToScreen(window, &mut origin);
        let (anchor, island) = dropdown_placement(rc, origin);
        builder = builder.with_exclude(island);

        // A popup is a modal loop, so opening goes through `popup_host` (#1725). This is a route
        // that has no `WindowState` at all (it touches only the bar's own state).
        let cmd =
            crate::presentation::windows::window_state::popup_host::open(builder, window, anchor);

        if cmd == 0 {
            return; // canceled
        }
        choose_drive(state, window, cmd - 1);
    }
}

/// Returns the dropdown's anchor (the bottom-left of the island) and its exclusion rectangle
/// (the island itself) in screen coordinates.
///
/// `client` is the bar's client rectangle, and `origin` is the screen coordinates of the client
/// origin. The island is made the exclusion rectangle because of #2558: when the popup does not
/// fit below and flips upward, taking the anchor (the bottom of the island) as the reference
/// makes the popup overlap the island, and releasing the press that opened it executes the
/// bottom-most item. The anchor is built from the exclusion rectangle, so the two can never
/// disagree on separate coordinates.
fn dropdown_placement(client: RECT, origin: POINT) -> ((i32, i32), RECT) {
    let island = RECT {
        left: origin.x + client.left,
        top: origin.y + client.top,
        right: origin.x + client.right,
        bottom: origin.y + client.bottom,
    };
    ((island.left, island.bottom), island)
}

/// Selects the drive at `index`, notifies the parent and has it navigate to that drive root.
///
/// The common exit for selection from the dropdown and execution from assistive technology
/// ([`accessible`](super::accessible)).
///
/// Since an item was explicitly chosen, the parent is always notified even if the selection is
/// the same. The selection follows the drive of the current path (#972), so choosing `C:` from
/// `C:\Windows` is "the same selection", but the user's intent is to return to directly under
/// the drive. An early return here would leave that route unresponsive. Only the redraw is
/// limited to when the selection changed.
pub(crate) unsafe fn choose_drive(state: &DriveBarState, window: HWND, index: usize) {
    if state.selected.get() != Some(index) {
        state.selected.set(Some(index));
        invalidate(window);
    }
    unsafe { notify_parent(window) };
}

/// Sends the same `WM_COMMAND(id, CBN_SELCHANGE)` as the system COMBOBOX to the parent.
unsafe fn notify_parent(window: HWND) {
    unsafe {
        let Ok(parent) = GetParent(window) else {
            return;
        };
        let id = GetDlgCtrlID(window) as u32 & 0xFFFF;
        let wparam = ((CBN_SELCHANGE as usize) << 16) | id as usize;
        SendMessageW(
            parent,
            WM_COMMAND,
            Some(WPARAM(wparam)),
            Some(LPARAM(window.0 as isize)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{DriveBarAction, context_actions, dropdown_placement};
    use windows::Win32::Foundation::{POINT, RECT};

    fn drives() -> Vec<String> {
        vec!["C:\\".to_string(), "E:\\".to_string()]
    }

    #[test]
    fn context_actions_follow_selected_drive_kind() {
        let only_e = |c: char| c == 'E';
        let none = |_: char| false;
        let only_e_subst = |c: char| c == 'E';
        // No selection
        assert!(context_actions(&drives(), None, only_e, none, none).is_empty());
        // Neither (C)
        assert!(context_actions(&drives(), Some(0), only_e, none, none).is_empty());
        // Removable and not subst → Eject only
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, none, none),
            vec![DriveBarAction::Eject("E:\\".to_string())]
        );
        // subst and removable → Unmount only (Eject is not offered)
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, only_e_subst, none),
            vec![DriveBarAction::Unmount('E')]
        );
        // subst and not removable → Unmount only
        assert_eq!(
            context_actions(&drives(), Some(1), none, only_e_subst, none),
            vec![DriveBarAction::Unmount('E')]
        );
        // Network drive → Disconnect only (#1378). A network drive is not a removal target, but
        // even if both checks hold, Disconnect takes priority
        let only_e_network = |c: char| c == 'E';
        assert_eq!(
            context_actions(&drives(), Some(1), none, none, only_e_network),
            vec![DriveBarAction::DisconnectNetwork('E')]
        );
        assert_eq!(
            context_actions(&drives(), Some(1), only_e, none, only_e_network),
            vec![DriveBarAction::DisconnectNetwork('E')]
        );
        // subst comes first (even if the real entity of the subst is on the network, the letter
        // itself is a subst)
        assert_eq!(
            context_actions(&drives(), Some(1), none, only_e_subst, only_e_network),
            vec![DriveBarAction::Unmount('E')]
        );
        // Out of range
        assert!(context_actions(&drives(), Some(2), only_e, only_e_subst, none).is_empty());
    }

    /// The dropdown opens with the island as its exclusion rectangle (#2558).
    ///
    /// When it does not fit below and flips upward, without an exclusion rectangle the bottom
    /// edge of the popup lines up with the bottom edge of the island and covers it, and
    /// releasing the press that opened it executes the bottom-most drive (on a real machine's
    /// main, just pressing and releasing moved from `C:\` to the bottom-most `P:\`; this was
    /// measured). The placement calculation itself is pinned by the tests of
    /// `popup_menu::layout`, so here we check that **this entry point makes the island itself the
    /// exclusion rectangle and takes the anchor from the same pair**. The values of the
    /// rectangle are asserted through `dropdown_placement`, and that the entry point goes through
    /// it is checked on the writing side (a popup cannot be opened without an HWND; comments are
    /// dropped).
    #[test]
    fn the_dropdown_excludes_its_island() {
        // A bar whose client (0,0)-(200,32) is at screen (100,1000).
        let client = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 32,
        };
        let (anchor, island) = dropdown_placement(client, POINT { x: 100, y: 1000 });
        // The exclusion rectangle is the whole island (with a height of 0 or a missed origin
        // conversion, the reference for the upward flip would be the same as the anchor).
        assert_eq!(
            (island.left, island.top, island.right, island.bottom),
            (100, 1000, 300, 1032)
        );
        // The anchor is the bottom-left of the island.
        assert_eq!(anchor, (100, 1032));

        let src = crate::source_of!("event_handler.rs");
        let body = src
            .split("unsafe fn open_dropdown(")
            .nth(1)
            .expect("`open_dropdown` not found. The scan is broken");
        let end = body
            .find("\n}\n")
            .expect("the end of `open_dropdown` not found. The scan is broken");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("let (anchor, island) = dropdown_placement(")
                && code.contains(".with_exclude(island)")
                && code.contains("popup_host::open(builder, window, anchor)"),
            "`open_dropdown` does not pass the island as the exclusion rectangle (#2558):\n{code}"
        );
    }
}
