//! Exposes the items of the breadcrumb bar (#676) to assistive technology (#1222).
//!
//! The COM conventions, the child id rules and the sending of WinEvents belong to
//! [`accessibility::bar`](crate::presentation::accessibility::bar). All this module does is
//! enumerate "which levels are laid out now".
//!
//! # Omitted segments are exposed too
//!
//! When the bar is too narrow, segments are **omitted from the leading side (the ancestors)**, so
//! the layout (`layouts`) is not 1:1 with the segment list. Even so, the child id is carried
//! through from the absolute index into `segments`, and the omitted ancestors are also listed as
//! `OFFSCREEN`. Navigation is sent by absolute index, so **it can run even when the item is not
//! on screen** — in contrast to a button dropped for width on the command bar, which cannot be
//! pressed from anywhere; dropping them here would become a constraint on the assistive
//! technology side where "you cannot go back to an ancestor only when the screen is narrow".
//!
//! # Chevrons are exposed as items too (#825)
//!
//! A chevron is a pressable element that "lists the child folders of that level", so it is exposed
//! alternating with the segments (the child id `2i` is segment `i`, and `2i+1` is the chevron right
//! after it). Without exposing it, assistive technology would have no way at all to reach the
//! flyout.
//!
//! However, **a chevron that is not on screen is disabled** (it is not given a default action
//! either). Without a rectangle, the position to open the flyout cannot be decided and running it
//! would do nothing = it would say "can be pressed" when it cannot be pressed. The omitted
//! ancestors themselves can be navigated to from the segment side.
//!
//! The ellipsis "…" is not made an item. Its role (navigating to the collapsed ancestors) is
//! already fulfilled by the segment items listed as `OFFSCREEN`.

use super::CLASS_NAME;
use super::event_handler::{FlyoutOrigin, FlyoutRequest, flyout_request, post_flyout_request};
use super::state::{BreadcrumbState, HitZone};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_BUTTONMENU, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};

/// What `index` points at among the exposed items.
///
/// The **single definition source** of the convention that alternates segments and chevrons. Both
/// the enumeration ([`snapshot`]) and the execution ([`do_default_action`]) go through here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    /// The segment `segment` itself (a click navigates to that level).
    Segment(usize),
    /// The chevron right after segment `segment` (a click shows the flyout of child folders).
    Chevron(usize),
}

/// Maps an index in exposure order to an [`ItemKind`].
fn item_kind_of(index: usize) -> ItemKind {
    let segment = index / 2;
    if index.is_multiple_of(2) {
        ItemKind::Segment(segment)
    } else {
        ItemKind::Chevron(segment)
    }
}

/// The hook that hands this bar's implementation to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The state of the live breadcrumb bar. `None` if it no longer exists.
///
/// # Safety
///
/// Assumes a single UI thread and no reentrancy, and is used only in short scopes.
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut BreadcrumbState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BreadcrumbState).as_mut() }
}

/// The layout of segment `index`. Because some drop out on overflow, it is looked up by absolute
/// index (not by an index into `layouts`).
fn layout_of(state: &BreadcrumbState, index: usize) -> Option<&super::state::SegmentLayout> {
    state.layouts.iter().find(|l| l.index == index)
}

/// Enumerates the segments and chevrons currently laid out.
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let navigate = crate::fl!("acc-action-navigate");
    let expand = crate::fl!("acc-action-expand");

    let mut items = Vec::with_capacity(state.segments.len() * 2);
    for (index, segment) in state.segments.iter().enumerate() {
        let layout = layout_of(state, index);
        // This bar does not receive keyboard focus (reaching it with Tab is #827). Setting
        // FOCUSABLE would make assistive technology wrongly believe it can move focus here.
        let base = ItemStateInput {
            focusable: false,
            bar_visible,
            bar_focused,
            ..Default::default()
        };
        items.push(BarItem {
            name: segment.label.clone(),
            role: ROLE_SYSTEM_PUSHBUTTON,
            state: bar::item_state(ItemStateInput {
                available: true,
                pressed: state.pressed == Some(HitZone::Segment(index)),
                on_screen: layout.is_some(),
                ..base
            }),
            rect: layout.map(|l| l.segment_rect),
            action: Some(navigate.clone()),
        });
        // The chevron. One with no rectangle (a collapsed ancestor, or one squeezed out at the
        // right edge) has no position to open at, so it is disabled and given no default action.
        let chevron_rect = layout.and_then(|l| l.chevron_rect);
        items.push(BarItem {
            name: crate::fl!("acc-name-breadcrumb-chevron", name = segment.label.as_str()),
            role: ROLE_SYSTEM_BUTTONMENU,
            state: bar::item_state(ItemStateInput {
                available: chevron_rect.is_some(),
                pressed: state.pressed == Some(HitZone::Chevron(index))
                    || state.pending_chevron == Some(index),
                on_screen: chevron_rect.is_some(),
                ..base
            }) | STATE_SYSTEM_HASPOPUP,
            rect: chevron_rect,
            action: chevron_rect.is_some().then(|| expand.clone()),
        });
    }

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        // Focus belongs to Win32 (a bar that receives it by click).
        focus_authority: None,
        items,
    })
}

/// Runs the default action of the item at exposure-order `index`.
///
/// For a segment it navigates to that level; for a chevron it shows the flyout of that level's
/// child folders. In both cases it sends to the parent **after releasing the borrow** (the parent
/// navigates during this notification and reads and writes this bar).
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    /// What is sent after releasing the borrow.
    enum Send {
        /// Navigate to the level of segment `usize`.
        Navigate(usize),
        /// Open the flyout.
        Flyout(FlyoutRequest),
    }

    // The borrow lasts only inside this block. For a chevron, the position to open at (screen
    // coordinates) is built beforehand.
    let pending = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        match item_kind_of(index) {
            ItemKind::Segment(i) if i < state.segments.len() => Send::Navigate(i),
            ItemKind::Chevron(i) if i < state.segments.len() => {
                // A chevron with no rectangle is disabled (`snapshot` gives it no action so
                // normally we do not get here, but this also closes the route where a client hits
                // the child id directly).
                match flyout_request(state, hwnd, FlyoutOrigin::Chevron(i)) {
                    Some(request) => Send::Flyout(request),
                    None => return false,
                }
            }
            _ => return false,
        }
    };
    let Ok(parent) = (unsafe { GetParent(hwnd) }) else {
        return false;
    };
    match pending {
        Send::Navigate(segment_index) => {
            send_app_message(
                parent,
                AppMessage::BreadcrumbSegmentClicked { segment_index },
            );
        }
        Send::Flyout(request) => post_flyout_request(parent, request),
    }
    true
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
        let current = BarSignature {
            // Navigating replaces the whole segment list. Moving to a different folder at the same
            // depth also changes the names, so this version catches it. There is one chevron per
            // segment and its name is built from the segment name, so the label list alone decides
            // what a child id points at.
            structure: bar::digest(state.segments.iter().map(|s| s.label.as_str())),
            // A segment can always be navigated to, but **a chevron's availability depends on
            // whether it has a rectangle** (when the bar narrows and ancestors collapse, it can no
            // longer be opened, #825). Fixing this at 0 would leave assistive technology holding a
            // chevron it still says "can be pressed".
            states: bar::digest(
                (0..state.segments.len())
                    .map(|i| layout_of(state, i).and_then(|l| l.chevron_rect).is_some()),
            ),
            item_count: state.segments.len() * 2,
            focused: None,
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

    #[test]
    fn items_alternate_between_a_segment_and_its_chevron() {
        // The child id convention itself. If this drifts by one, assistive technology would open
        // the flyout while believing it ran "navigate" (or the reverse).
        assert_eq!(item_kind_of(0), ItemKind::Segment(0));
        assert_eq!(item_kind_of(1), ItemKind::Chevron(0));
        assert_eq!(item_kind_of(2), ItemKind::Segment(1));
        assert_eq!(item_kind_of(3), ItemKind::Chevron(1));
    }

    #[test]
    fn every_segment_contributes_exactly_one_pair() {
        // Exposure order 0..2n covers segments 0..n exactly once each with "navigate" and
        // "expand".
        for segments in 1usize..8 {
            let mut seen_segments = Vec::new();
            let mut seen_chevrons = Vec::new();
            for index in 0..segments * 2 {
                match item_kind_of(index) {
                    ItemKind::Segment(i) => seen_segments.push(i),
                    ItemKind::Chevron(i) => seen_chevrons.push(i),
                }
            }
            let expected: Vec<usize> = (0..segments).collect();
            assert_eq!(seen_segments, expected, "segments={segments}");
            assert_eq!(seen_chevrons, expected, "segments={segments}");
        }
    }
}
