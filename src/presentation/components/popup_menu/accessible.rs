//! Exposes the custom popup menu to assistive technology (#853).
//!
//! With the standard `TrackPopupMenu`, the OS exposed the content. Once we switch to custom
//! drawing, a screen reader sees only an "empty window" as it is, which is the same as the menu
//! not existing. The COM conventions, the child id rules and the WinEvent emission live in
//! [`accessibility::bar`](crate::presentation::accessibility::bar), so this module only
//! enumerates "which items exist now and which one is selected".
//!
//! # Handling of focus
//!
//! The popup does not take the Win32 focus (`WS_EX_NOACTIVATE`; the same as the standard menu).
//! Therefore `bar::has_focus` is always false, but **it is this popup that receives the input
//! while it is open**, so the container is reported as "has focus". If this stayed false, the
//! selected item could not claim `STATE_SYSTEM_FOCUSED` and the reading position would not be
//! conveyed.

use super::window::{PopupWindowState, RenderItem, WM_POPUP_INVOKE, state_of};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_MENUITEM, ROLE_SYSTEM_MENUPOPUP, ROLE_SYSTEM_SEPARATOR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, STATE_SYSTEM_CHECKED};

/// The entrance that hands this popup's implementation to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The state of a live popup. `None` if it is already gone.
fn live_state<'a>(hwnd: HWND) -> Option<&'a PopupWindowState> {
    // `state_of` checks the class name, so even if the value of a destroyed HWND has been reused
    // for another window, it is not read by mistake.
    unsafe { state_of(hwnd) }
}

/// Enumerates the current items.
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = live_state(hwnd)?;
    let bar_visible = bar::is_visible(hwnd);
    let selected = state.selected.get();
    let m = state.metrics;
    let l = &state.layout;
    let viewport_top = l.viewport_top(m);
    let viewport_bottom = viewport_top + l.viewport_height(m);
    let scroll = state.scroll.get();

    let items = state
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let top = viewport_top - scroll + l.tops[index];
            let bottom = top + l.heights[index];
            // An item that is not on the screen (the band) has no rectangle = `OFFSCREEN`. This
            // says it can be reached by scrolling (the meaning differs from `INVISIBLE`, #1222).
            let on_screen = bottom > viewport_top && top < viewport_bottom;
            let rect = on_screen.then_some(RECT {
                left: m.pad_x,
                top,
                right: l.width - m.pad_x,
                bottom,
            });
            let (state, action) =
                expose_item(item, selected == Some(index), on_screen, bar_visible);
            BarItem {
                name: item.label.clone(),
                role: if item.separator {
                    ROLE_SYSTEM_SEPARATOR
                } else {
                    ROLE_SYSTEM_MENUITEM
                },
                state,
                rect,
                action,
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_MENUPOPUP,
        extra_state: 0,
        // See "Handling of focus" in the module comment. The Win32 focus is not taken, so if we
        // left it to `GetFocus()`, both `accFocus` and the container state would be unfocused
        // forever.
        focus_authority: Some(true),
        items,
    })
}

/// Maps one item to (state bits, default action) for assistive technology.
///
/// **Attach the default action only to items that can be executed.** If it were also attached to
/// a disabled item, `accDoDefaultAction` of the common provider would see "there is an action"
/// and call it, and [`do_default_action`] would reject it with `E_FAIL` — the three of "dimmed
/// (`UNAVAILABLE`)", "exposed as pressable" and "actually pressable" would be made by separate
/// decisions. This is the single branch point for all three, and
/// `exposure_matches_invoke_availability` pins their agreement.
fn expose_item(
    item: &RenderItem,
    focused: bool,
    on_screen: bool,
    bar_visible: bool,
) -> (u32, Option<String>) {
    let state = bar::item_state(ItemStateInput {
        focusable: item.selectable(),
        focused,
        // See "Handling of focus" in the module comment.
        bar_focused: true,
        available: item.enabled,
        on_screen,
        bar_visible,
        ..Default::default()
    }) | if item.has_submenu {
        // Unless it says "there is a submenu that can be opened", assistive technology cannot
        // convey that the item can be expanded with the → key.
        STATE_SYSTEM_HASPOPUP
    } else {
        0
    } | if item.checked {
        // The same meaning as the drawn check mark (`MF_CHECKED` of the standard menu). With
        // `TrackPopupMenu` the OS exposed it, and unless it is set, the current state such as tag
        // attach/detach is not read aloud. It is independent of availability and can be set while
        // disabled (a required column that cannot be removed, #836).
        STATE_SYSTEM_CHECKED
    } else {
        0
    };
    let action = item.selectable().then(|| {
        if item.has_submenu {
            crate::fl!("acc-action-expand")
        } else {
            crate::fl!("acc-action-press")
        }
    });
    (state, action)
}

/// Executes the item at display order `index`.
///
/// The subject of execution is the modal loop of [`session`](super::session), whose state lives
/// on the stack and cannot be touched from here. **Post a private message to the window itself**
/// and let the loop pick it up (the destination HWND decides the level, so even an item of a deep
/// submenu reaches the correct level).
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = live_state(hwnd) else {
        return false;
    };
    if state.items.get(index).is_none_or(|item| !item.selectable()) {
        return false;
    }
    unsafe { PostMessageW(Some(hwnd), WM_POPUP_INVOKE, WPARAM(index), LPARAM(0)) }.is_ok()
}

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`).
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// Sends a WinEvent if anything changed since the last notification. Call it after moving the
/// selection or scrolling.
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = live_state(hwnd) else {
            return;
        };
        let current = BarSignature {
            // The order of the items does not change while open, but it is taken from the order as
            // the convention says.
            structure: bar::digest(state.items.iter().map(|item| item.label.as_str())),
            // The state that affects reading aloud = availability and check. It does not change
            // while open, but it is kept aligned with the source of the state bits that
            // `expose_item` exposes.
            states: bar::digest(state.items.iter().map(|item| (item.enabled, item.checked))),
            item_count: state.items.len(),
            focused: state.selected.get(),
            // A menu item has no concept of "selection" (the focus itself serves as the
            // emphasis).
            selected: None,
            bar_focused: true,
        };
        let mut last = state.last_a11y.get();
        let events = bar::events_for(current, &mut last);
        state.last_a11y.set(last);
        events
    };
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Controls::STATE_SYSTEM_UNAVAILABLE;
    use windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_FOCUSED;

    fn item(label: &str, enabled: bool, separator: bool, has_submenu: bool) -> RenderItem {
        RenderItem {
            label: label.to_string(),
            glyph: None,
            enabled,
            checked: false,
            separator,
            has_submenu,
        }
    }

    /// An item made checked with `add_check_item`.
    fn checked_item(label: &str, enabled: bool) -> RenderItem {
        RenderItem {
            checked: true,
            ..item(label, enabled, false, false)
        }
    }

    #[test]
    fn checked_items_expose_state_system_checked() {
        // The same decision as the drawn check mark is also exposed to assistive technology
        // (#2255). Unless it is set, "assigned" and "not assigned" are read as the same state in
        // the tag submenu.
        let (checked, checked_action) = expose_item(&checked_item("仕事", true), false, true, true);
        let (unchecked, unchecked_action) =
            expose_item(&item("仕事", true, false, false), false, true, true);
        assert_ne!(checked & STATE_SYSTEM_CHECKED, 0);
        assert_eq!(unchecked & STATE_SYSTEM_CHECKED, 0);
        // The check does not pollute availability or the default action (only the one CHECKED bit
        // differs).
        assert_eq!(checked & !STATE_SYSTEM_CHECKED, unchecked);
        assert_eq!(checked_action, unchecked_action);

        // Checked while disabled (a required column that cannot be removed) says both.
        let (locked, locked_action) = expose_item(&checked_item("名前", false), false, true, true);
        assert_ne!(locked & STATE_SYSTEM_CHECKED, 0);
        assert_ne!(locked & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert!(locked_action.is_none());
    }

    #[test]
    fn exposure_matches_invoke_availability() {
        // Pins that the three of "dim it (`UNAVAILABLE`)", "expose the default action" and
        // "actually accept execution (the acceptance condition of `do_default_action`)" are
        // **the same decision**. If they drift apart, assistive technology reads "pressable" and
        // the press ends in `E_FAIL`.
        for spec in [
            item("開く", true, false, false),
            item("貼り付け", false, false, false), // add_disabled_item
            item("", false, true, false),          // separator line
            item("パスのコピー", true, false, true), // submenu
            checked_item("名前", false),           // required column that cannot be removed (#836)
        ] {
            let (state, action) = expose_item(&spec, false, true, true);
            assert_eq!(
                action.is_some(),
                spec.selectable(),
                "{}: exposure vs. executability",
                spec.label
            );
            assert_eq!(
                state & STATE_SYSTEM_UNAVAILABLE.0 == 0,
                spec.enabled,
                "{}: dimming vs. executability",
                spec.label
            );
        }
    }

    #[test]
    fn the_focused_item_says_so_even_though_the_popup_has_no_win32_focus() {
        // The popup does not take the Win32 focus (`WS_EX_NOACTIVATE`). Even so, the selected item
        // claims `FOCUSED` (the container side is handled by `BarSnapshot::focus_authority`).
        let spec = item("開く", true, false, false);
        let (focused, _) = expose_item(&spec, true, true, true);
        let (idle, _) = expose_item(&spec, false, true, true);
        assert!(focused & STATE_SYSTEM_FOCUSED != 0);
        assert!(idle & STATE_SYSTEM_FOCUSED == 0);
    }

    #[test]
    fn items_scrolled_out_of_the_band_are_offscreen_not_invisible() {
        use windows::Win32::UI::Controls::{STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN};
        // An item hidden by scrolling is "reachable by operating" = `OFFSCREEN`. If mixed with
        // `INVISIBLE`, where the whole menu is gone, assistive technology would convey "it no
        // longer exists" (the convention of #1222).
        let spec = item("コマンド 40", true, false, false);
        let (hidden, _) = expose_item(&spec, false, false, true);
        assert!(hidden & STATE_SYSTEM_OFFSCREEN.0 != 0);
        assert!(hidden & STATE_SYSTEM_INVISIBLE.0 == 0);
    }
}
