//! Exposes the items of the command bar (#677) to assistive technology (#1222).
//!
//! The COM conventions, the child id rules and the sending of WinEvents belong to
//! [`accessibility::bar`](crate::presentation::accessibility::bar). All this module does is
//! enumerate "which buttons are laid out now, and in what state".
//!
//! # The child id follows the **declaration order** (not the layout order)
//!
//! When the bar is too narrow, buttons drop from the back, so the index into the layout actually
//! laid out (`layouts`) moves with the width. If that were the child id, merely changing the window
//! width would make assistive technology's cache point at a different button. So the child id is
//! fixed to the **declaration order + "…"** of the primary button list of the effective
//! configuration (`state.buttons`, #2604), and the correspondence with the layout is mapped by
//! [`layout_index_of`] / [`item_index_of`]. The two coincide only when the width is sufficient
//! (the same reason `overflow_index` differs from `buttons.len()`).

use super::state::CommandBarState;
use super::{CLASS_NAME, commands, event_handler};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_BUTTONDROPDOWN, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};

/// The hook that hands this bar's implementation to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The state of the live command bar. `None` if it no longer exists.
///
/// # Safety
///
/// Assumes a single UI thread and no reentrancy, and is used only in short scopes.
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut CommandBarState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CommandBarState).as_mut() }
}

/// Maps an item index in declaration order to the index into the layout actually laid out
/// (`layouts`).
///
/// - A button that dropped for lack of width has no layout (`None`)
/// - The "…" is last in declaration order, but in the layout it comes **right after the primary
///   buttons that were laid out**
/// - At a width where not even one button can be laid out, the "…" is not placed either
///   (`laid_out == 0`)
fn layout_index_of(
    item: usize,
    primary_count: usize,
    primary_shown: usize,
    laid_out: usize,
) -> Option<usize> {
    if laid_out == 0 {
        return None;
    }
    if item == primary_count {
        return Some(primary_shown);
    }
    (item < primary_shown).then_some(item)
}

/// The inverse of [`layout_index_of`]. Maps an index into the layout back to an item index in
/// declaration order.
///
/// Hover / pressed / focus are all held as indices into the layout, so they are mapped back with
/// this before being put into a notification (the child id).
fn item_index_of(layout: usize, primary_count: usize, primary_shown: usize) -> Option<usize> {
    if layout == primary_shown {
        Some(primary_count)
    } else if layout < primary_shown {
        Some(layout)
    } else {
        None
    }
}

/// The spoken name of the item at declaration order `index`.
///
/// Like the tooltip (`tooltip_text`), it is looked up from [`commands::label`], but the shortcut
/// is not appended (in speech, `accKeyboardShortcut` handles it separately). The order is the
/// button list the bar actually holds (the effective configuration reflecting `[command_bar]`,
/// #2604).
fn item_name(state: &CommandBarState, index: usize) -> String {
    if index == state.buttons.len() {
        return crate::fl!("cmd-overflow");
    }
    state
        .buttons
        .get(index)
        .map(|b| commands::label(b.id))
        .unwrap_or_default()
}

/// Enumerates the buttons currently laid out.
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let primary_count = state.buttons.len();
    let laid_out = state.layouts.len();
    let action = crate::fl!("acc-action-press");

    let items = (0..=primary_count)
        .map(|index| {
            let layout = layout_index_of(index, primary_count, state.primary_shown, laid_out);
            let enabled = if index == primary_count {
                state.overflow.enabled
            } else {
                state.buttons[index].enabled
            };
            // A button with no layout (dropped for width) cannot be run from anywhere. What goes on
            // the "…" overflow menu is the `overflow` list of the effective configuration, and
            // the dropped primary buttons are not included in it. It does less harm not to say
            // "can be pressed".
            let available = enabled && layout.is_some();
            BarItem {
                name: item_name(state, index),
                role: if index == primary_count {
                    ROLE_SYSTEM_BUTTONDROPDOWN
                } else {
                    ROLE_SYSTEM_PUSHBUTTON
                },
                state: bar::item_state(ItemStateInput {
                    focusable: true,
                    // `focused` / `pressed` are held as indices into the layout. To avoid confusing
                    // an item with no layout with "nothing is pressed (None)", check existence
                    // first.
                    focused: layout.is_some() && state.focused == layout,
                    bar_focused,
                    available,
                    pressed: layout.is_some() && state.pressed == layout,
                    on_screen: layout.is_some(),
                    bar_visible,
                    ..Default::default()
                }),
                // The layout is looked up with `get`. The validity of the index `layout_index_of`
                // returns depends on the invariant of `recompute_layout`, "`layouts.len() ==
                // primary_shown + 1`", and with indexing, the moment that breaks a query from
                // assistive technology would panic (= the app crashes).
                rect: layout.and_then(|l| state.layouts.get(l)).map(|l| l.rect),
                action: available.then(|| action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        // Focus belongs to Win32 (a bar that receives it by click).
        focus_authority: None,
        items,
    })
}

/// Presses the button at declaration order `index`.
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let activation = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        let Some(layout) = layout_index_of(
            index,
            state.buttons.len(),
            state.primary_shown,
            state.layouts.len(),
        ) else {
            return false;
        };
        unsafe { event_handler::activation_for(state, hwnd, layout) }
    };
    // Release the borrow before running it (running sends synchronously to the parent, and the
    // parent reads this bar back).
    match activation {
        Some(activation) => {
            unsafe { event_handler::perform(hwnd, activation) };
            true
        }
        None => false,
    }
}

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`).
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// Sends a WinEvent if anything changed since the last notification. Assumed to be called after
/// every message.
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let primary_count = state.buttons.len();
        let current = BarSignature {
            // The purpose of the version is "did what a child id points at change", so it is judged
            // by the sequence of **command ids**, not names. Judged by names, this function is
            // called on every message (= it would look up Fluent for every button each time the
            // mouse moves), and a language switch, which does not change the child id
            // correspondence, would also fire REORDER.
            structure: bar::digest(
                state
                    .buttons
                    .iter()
                    .chain(std::iter::once(&state.overflow))
                    .map(|b| b.id),
            ),
            // Buttons switch between enabled and disabled depending on the selection. Neither the
            // names nor the order change, so without watching this, assistive technology would
            // keep a stale availability.
            states: bar::digest(
                state
                    .buttons
                    .iter()
                    .map(|b| b.enabled)
                    .chain(std::iter::once(state.overflow.enabled)),
            ),
            // The primary buttons + "…". The target of the notification when availability changes.
            item_count: primary_count + 1,
            focused: state
                .focused
                .and_then(|l| item_index_of(l, primary_count, state.primary_shown)),
            // Buttons have no concept of selection.
            selected: None,
            bar_focused: bar::has_focus(hwnd),
        };
        bar::events_for(current, &mut state.last_a11y)
    };
    // Release the borrow before sending. A WinEvent hook can run synchronously in-process, so even
    // if a client reads this bar back, the state is not borrowed twice.
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state with 5 primary buttons + the "…", all laid out.
    const PRIMARY: usize = 5;

    #[test]
    fn every_button_maps_to_its_own_slot_when_everything_fits() {
        for item in 0..PRIMARY {
            assert_eq!(
                layout_index_of(item, PRIMARY, PRIMARY, PRIMARY + 1),
                Some(item)
            );
        }
        // The "…" is last in declaration order, and last in the layout too.
        assert_eq!(
            layout_index_of(PRIMARY, PRIMARY, PRIMARY, PRIMARY + 1),
            Some(PRIMARY)
        );
    }

    #[test]
    fn dropped_buttons_have_no_slot_but_the_overflow_moves_up() {
        // Only 3 are laid out for lack of width (the layout is 3 + "…" = 4).
        let shown = 3;
        let laid_out = shown + 1;
        assert_eq!(layout_index_of(2, PRIMARY, shown, laid_out), Some(2));
        assert_eq!(
            layout_index_of(3, PRIMARY, shown, laid_out),
            None,
            "a dropped button has no layout"
        );
        assert_eq!(layout_index_of(4, PRIMARY, shown, laid_out), None);
        // The "…" is 5th in declaration order, but moves up to 3rd in the layout. Looking it up
        // by `buttons.len()` here would press a different button.
        assert_eq!(
            layout_index_of(PRIMARY, PRIMARY, shown, laid_out),
            Some(shown)
        );
    }

    #[test]
    fn nothing_is_reachable_when_the_bar_is_too_narrow_to_lay_out_anything() {
        // At a width where not even one primary button fits, the "…" is not placed either (the
        // early return of `recompute_layout`).
        for item in 0..=PRIMARY {
            assert_eq!(layout_index_of(item, PRIMARY, 0, 0), None, "item {item}");
        }
    }

    #[test]
    fn slot_and_item_index_round_trip() {
        for shown in 0..=PRIMARY {
            let laid_out = shown + 1;
            for item in 0..=PRIMARY {
                if let Some(layout) = layout_index_of(item, PRIMARY, shown, laid_out) {
                    assert_eq!(
                        item_index_of(layout, PRIMARY, shown),
                        Some(item),
                        "shown={shown} item={item}"
                    );
                }
            }
        }
    }

    #[test]
    fn slots_beyond_the_overflow_map_back_to_nothing() {
        // The layout is only "`shown` primary buttons + the '…'". Indices beyond that have no item.
        assert_eq!(item_index_of(4, PRIMARY, 3), None);
    }
}
