//! Exposes the items of the drive bar (#832) to assistive technology (#1222).
//!
//! The COM conventions, the child id rules and the sending of WinEvents are held by
//! [`accessibility::bar`](crate::presentation::accessibility::bar). All this module does is
//! enumerate "which drive is selected now, and what else there is".
//!
//! # The drive list is exposed even while closed
//!
//! This bar is a self-drawn replacement of the system COMBOBOX (#832), and the dropdown is a
//! self-drawn popup (#853). While it is **open**, the popup itself (`popup_menu::accessible`)
//! exposes the menu items, but while it is closed it is nothing but "an island with the name of
//! the selected drive written on it". With only that, assistive technology cannot say "which
//! other drives there are", and it cannot convey the choices without making the user open the
//! dropdown. So it lines up all the drives as children of the COMBOBOX, and reports those not
//! on screen as `OFFSCREEN`.

use super::CLASS_NAME;
use super::event_handler;
use super::state::DriveBarState;
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_COMBOBOX, ROLE_SYSTEM_LISTITEM, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// The hook that hands this bar's implementation to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The state of a live drive bar. `None` if it is already gone.
///
/// # Safety
///
/// Use it only in a short scope, on the premise of a single UI thread and no re-entrancy.
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a DriveBarState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DriveBarState).as_ref() }
}

/// Enumerates the current drive list.
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let selected = state.selected.get();
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let action = crate::fl!("acc-action-navigate");

    let items = state
        .drives
        .borrow()
        .iter()
        .enumerate()
        .map(|(index, drive)| {
            // Only the selected drive is drawn on the island. The rest appear on screen only once
            // the dropdown is opened (`OFFSCREEN` means "reachable by operating it").
            let is_selected = selected == Some(index);
            BarItem {
                name: drive.clone(),
                role: ROLE_SYSTEM_LISTITEM,
                state: bar::item_state(ItemStateInput {
                    selectable: true,
                    selected: is_selected,
                    // There is no per-item keyboard focus (the focus sits on the island itself,
                    // and the Down arrow / F4 opens the dropdown).
                    focusable: false,
                    available: true,
                    on_screen: is_selected,
                    bar_visible,
                    bar_focused,
                    ..Default::default()
                }),
                rect: is_selected.then_some(client),
                action: Some(action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_COMBOBOX,
        // The island has a dropdown. Without saying so, assistive technology cannot tell that it
        // "can be opened".
        extra_state: STATE_SYSTEM_HASPOPUP,
        // The focus belongs to Win32 (the bar receives it on click).
        focus_authority: None,
        items,
    })
}

/// Selects the drive at display order `index` and navigates to its root.
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if index >= state.drives.borrow().len() {
        return false;
    }
    // The borrow of `drives` is closed here (`choose_drive` sends synchronously to the parent,
    // and the parent may read this bar's drive list back).
    unsafe { event_handler::choose_drive(state, hwnd, index) };
    true
}

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`).
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// Sends a WinEvent if anything changed since the last notification. Meant to be called after
/// every message.
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let selected = state.selected.get();
        let current = BarSignature {
            // The drive configuration is swapped by hot plug (#661).
            structure: bar::digest(state.drives.borrow().iter().map(|d| d.as_str())),
            // A drive item has no notion of availability (listed = selectable).
            states: 0,
            item_count: state.drives.borrow().len(),
            // There is no per-item focus. The focus sits on the island itself.
            focused: None,
            selected,
            bar_focused: bar::has_focus(hwnd),
        };
        let mut last = state.last_a11y.get();
        let events = bar::events_for(current, &mut last);
        state.last_a11y.set(last);
        events
    };
    // Send after releasing the borrow. A WinEvent hook can run synchronously in-process, so even
    // if the client reads this bar back, `drives` is not borrowed twice.
    bar::emit(hwnd, events);
}
