//! Exposes the items of the tab bar (#75) to assistive technology (#1222).
//!
//! The COM conventions, the child id rules and the sending of WinEvents are held by
//! [`accessibility::bar`](crate::presentation::accessibility::bar). All that is done here is to
//! enumerate "which tabs are lined up right now, and in what state".
//!
//! Tabs map 1:1 between `items` and `layouts`, so the child id is simply display order + 1.
//! However, **a tab that sticks out of the viewport** is reported as `OFFSCREEN`. While tab width
//! compression (#1255) is in effect nothing sticks out, so in practice this is reported only after
//! switching to horizontal scrolling (#1257). Tabs come and go with each scroll, so this is also
//! mixed into the state version ([`BarSignature::states`]) to be carried by the notification.
//!
//! The tab bar's attachments are added at the end — the new-tab (+) button (#679) is always 1
//! item, and the horizontal-scroll chevrons (#1257) are 2 items only while overflowing. All of
//! them are self-drawn and have no child window, so if they were not exposed they would be buttons
//! that can be pressed only with the mouse.
//!
//! The order is built from one place, [`item_actions`]. If the enumeration, the default action and
//! the count were written separately, a mismatch of the form "meant to select the last tab but the
//! + is pressed" would arise.

use super::scroll::{self, ScrollDir};
use super::state::TabState;
use super::{CLASS_NAME, event_handler, new_tab_button};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PAGETABLIST, ROLE_SYSTEM_PUSHBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// The hook that hands this bar's implementation to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The state of the live tab bar. `None` if it is already gone.
///
/// # Safety
///
/// Assuming a single UI thread and no reentrancy, use it only in short scopes.
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut TabState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TabState).as_mut() }
}

/// Whether `rect` overlaps `band` even slightly.
///
/// For a tab count that does not fit even at the lower limit of width compression (#1255), tabs
/// outside the viewport get only a layout and do not appear on screen (they come out when
/// scrolled by the horizontal scrolling of #1257). Unless this is judged by overlap rather than by
/// the existence of a rectangle, an invisible tab would be reported as "visible".
fn intersects(band: RECT, rect: RECT) -> bool {
    rect.left < band.right
        && rect.right > band.left
        && rect.top < band.bottom
        && rect.bottom > band.top
}

/// The range in which tabs are **actually drawn** (client rectangle ∩ viewport, #1257).
///
/// The tab bar's attachments (the + button and the chevrons) sit outside the viewport, so their
/// visibility is judged by the client rectangle. Tabs must not be judged by the client rectangle —
/// a tab scrolled left and tucked behind a chevron overlaps the client rectangle, but drawing is
/// clipped to the viewport, so it is **not visible**.
fn visible_band(hwnd: HWND) -> (RECT, RECT) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let band = match unsafe { live_state(hwnd) } {
        Some(state) => RECT {
            left: client.left.max(state.geometry.viewport_left),
            right: client.right.min(state.geometry.viewport_right),
            ..client
        },
        None => client,
    };
    (client, band)
}

/// Clips a tab's rectangle to the viewport (#1257).
///
/// The rectangle handed to assistive technology is made **the same boundary as drawing and mouse
/// hit testing**. If handed without clipping, the common provider's `accHitTest` scans items from
/// the start (tabs come before the attachments), so a tab with only part of it left behind a
/// chevron would be hit before the chevron, and `accLocation` would also report a boundary
/// extending under the attachment.
///
/// A tab that does not overlap the viewport gets width 0 and can no longer win a `PtInRect`. It is
/// not made `rect: None` — the common provider's `accLocation` makes `None` fall back to the whole
/// bar, which would lie even more broadly.
fn clip_to_band(rect: RECT, band: RECT) -> RECT {
    // Settle first so that `clamp` does not panic even when the viewport is wider than the tab
    // bar or inverted.
    let (band_left, band_right) = (band.left, band.right.max(band.left));
    let (band_top, band_bottom) = (band.top, band.bottom.max(band.top));
    let left = rect.left.clamp(band_left, band_right);
    let top = rect.top.clamp(band_top, band_bottom);
    RECT {
        left,
        top,
        right: rect.right.clamp(band_left, band_right).max(left),
        bottom: rect.bottom.clamp(band_top, band_bottom).max(top),
    }
}

/// The visibility of tabs and the availability of the chevrons that reached an end, lined up.
///
/// It is split out so that the `OFFSCREEN` / `UNAVAILABLE` reported by [`snapshot`] and the version
/// of the change notification ([`BarSignature::states`]) are built **from the same derivation**.
/// Mixing the rectangles themselves into the version would let a mere resize without scrolling
/// flow as a state change.
fn item_states(state: &TabState, band: RECT) -> (Vec<bool>, [bool; 2]) {
    let on_screen = state
        .layouts
        .iter()
        .map(|l| intersects(band, l.tab_rect))
        .collect();
    let chevrons = [
        scroll::can_scroll(&state.geometry, state.scroll_x, ScrollDir::Left),
        scroll::can_scroll(&state.geometry, state.scroll_x, ScrollDir::Right),
    ];
    (on_screen, chevrons)
}

/// The default action of the item a child id points to.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ItemAction {
    /// Switch to the tab at display order `usize`.
    SelectTab(usize),
    /// Press the new-tab (+) button (#679).
    NewTab,
    /// Press a horizontal-scroll (#1257) chevron.
    Scroll(ScrollDir),
}

/// The display name of a tab for assistive technology. If it has a color, `"{caption}, {color
/// name}"` (#1437).
///
/// The change-detection digest hashes the same material (caption and color, [`tab_digest_key`]) —
/// changing only the color does not change the caption string itself, so hashing only the caption
/// would mean `EVENT_OBJECT_REORDER` is not sent on a color change, and assistive technology would
/// keep holding the old color name.
fn tab_display_name(item: &super::state::TabItem) -> String {
    match item.color {
        Some(color) => format!(
            "{}, {}",
            item.caption,
            crate::infrastructure::i18n::tr(color.label_key())
        ),
        None => item.caption.clone(),
    }
}

/// The digest material for one tab (#1437). The reason to hash **that material** without building
/// [`tab_display_name`] is that `notify_changes` runs after every message — building the name
/// would run a string allocation and a Fluent lookup for every colored tab on every
/// `WM_MOUSEMOVE`.
fn tab_digest_key(item: &super::state::TabItem) -> (&str, Option<crate::domain::tag::TagColor>) {
    (item.caption.as_str(), item.color)
}

/// The version of the order of exposed children ([`BarSignature::structure`]). The version of the
/// language switch ([`TabState::locale_epoch`](super::state::TabState::locale_epoch)) is mixed into
/// the material of the order — color names are translated in the current locale, so the name
/// changes even if only the language changes (#1437).
fn structure_digest(state: &super::state::TabState, actions: &[ItemAction]) -> u64 {
    let items = bar::digest(actions.iter().map(|action| match action {
        ItemAction::SelectTab(i) => tab_digest_key(&state.items[*i]),
        // Assign identifiers to the attachments so that they do not collide with captions.
        ItemAction::NewTab => ("\u{0}new-tab", None),
        ItemAction::Scroll(ScrollDir::Left) => ("\u{0}scroll-left", None),
        ItemAction::Scroll(ScrollDir::Right) => ("\u{0}scroll-right", None),
    }));
    bar::digest([items, u64::from(state.locale_epoch.get())].into_iter())
}

/// The order of exposed items. **The enumeration, the default action and the count are all built
/// from here.**
///
/// Tabs come first, attachments after. The chevrons (#1257) appear only while overflowing, so the
/// count is either `tab count + 1` or `+ 3`.
fn item_actions(tab_count: usize, overflow: bool) -> Vec<ItemAction> {
    let mut actions: Vec<ItemAction> = (0..tab_count).map(ItemAction::SelectTab).collect();
    actions.push(ItemAction::NewTab);
    if overflow {
        actions.push(ItemAction::Scroll(ScrollDir::Left));
        actions.push(ItemAction::Scroll(ScrollDir::Right));
    }
    actions
}

/// Enumerates the items currently lined up.
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let (client, band) = visible_band(hwnd);
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let (on_screen, chevron_enabled) = item_states(state, band);
    let switch = crate::fl!("acc-action-switch");
    let press = crate::fl!("acc-action-press");

    let items = item_actions(state.items.len(), state.geometry.overflow)
        .into_iter()
        .map(|action| match action {
            ItemAction::SelectTab(index) => {
                // Expose at the same boundary as drawing (the part sticking out of the viewport is
                // not handed over).
                let rect = state
                    .layouts
                    .get(index)
                    .map(|l| clip_to_band(l.tab_rect, band));
                let selected = state.selected_index == Some(index);
                BarItem {
                    name: tab_display_name(&state.items[index]),
                    role: ROLE_SYSTEM_PAGETAB,
                    state: bar::item_state(ItemStateInput {
                        selectable: true,
                        selected,
                        focusable: true,
                        // The tab bar has no per-item keyboard focus. The selected tab is also the
                        // focus position (the same treatment as Explorer's tabs).
                        focused: selected,
                        bar_focused,
                        available: true,
                        pressed: state.pressed_tab_index == Some(index),
                        on_screen: on_screen.get(index).copied().unwrap_or(false),
                        bar_visible,
                    }),
                    rect,
                    action: Some(switch.clone()),
                }
            }
            // The + button stays at the right end of the tab bar, so unlike tabs it does not go
            // off screen (it fails to overlap only while the width is less than one button).
            ItemAction::NewTab => {
                let rect = new_tab_button::rect_for(
                    &state.layouts,
                    &state.geometry,
                    state.client_width,
                    state.dpi,
                );
                BarItem {
                    name: crate::fl!("cmd-tab-new"),
                    role: ROLE_SYSTEM_PUSHBUTTON,
                    state: bar::item_state(ItemStateInput {
                        focusable: true,
                        bar_focused,
                        available: true,
                        pressed: state.pressed_new_tab,
                        on_screen: intersects(client, rect),
                        bar_visible,
                        ..Default::default()
                    }),
                    rect: Some(rect),
                    action: Some(press.clone()),
                }
            }
            // A chevron that reached an end is `UNAVAILABLE`. That pressing it does not move is
            // conveyed to assistive technology just as much as by the look (faded color).
            ItemAction::Scroll(dir) => {
                let rect = scroll::button_rect(dir, state.client_width, state.dpi);
                let enabled = chevron_enabled[usize::from(dir == ScrollDir::Right)];
                BarItem {
                    name: match dir {
                        ScrollDir::Left => crate::fl!("acc-name-tab-scroll-left"),
                        ScrollDir::Right => crate::fl!("acc-name-tab-scroll-right"),
                    },
                    role: ROLE_SYSTEM_PUSHBUTTON,
                    state: bar::item_state(ItemStateInput {
                        focusable: true,
                        bar_focused,
                        available: enabled,
                        pressed: state.pressed_scroll == Some(dir),
                        on_screen: intersects(client, rect),
                        bar_visible,
                        ..Default::default()
                    }),
                    rect: Some(rect),
                    // On reaching an end, drop the default action along with it. The common
                    // provider refuses `accDoDefaultAction` with `S_FALSE` as "an item without an
                    // action = a disabled button". Showing an executable action while saying
                    // `UNAVAILABLE` would put assistive technology in a state of "succeeded but
                    // nothing happened".
                    action: enabled.then(|| press.clone()),
                }
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_PAGETABLIST,
        extra_state: 0,
        // Focus belongs to Win32 (a tab bar that receives it by click).
        focus_authority: None,
        items,
    })
}

/// Runs the default action of the item at display order `index`.
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let message = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        let actions = item_actions(state.items.len(), state.geometry.overflow);
        match actions.get(index) {
            None => return false,
            // Scrolling (#1257) has nothing to tell the parent (it completes within the tab bar).
            Some(ItemAction::Scroll(dir)) => {
                // If it has reached an end, return **failure**. `snapshot` has already dropped the
                // default action in that case, so normally this is not reached, but derive the
                // success/failure from the same single condition as the availability (so that
                // "succeeded but nothing happened" cannot occur).
                if !scroll::can_scroll(&state.geometry, state.scroll_x, *dir) {
                    return false;
                }
                let delta = scroll::step_delta(&state.layouts, &state.geometry, *dir);
                let moved = scroll::set_scroll(state, state.scroll_x + delta);
                if moved {
                    unsafe {
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return moved;
            }
            Some(ItemAction::NewTab) => {
                crate::presentation::windows::main_window::app_message::AppMessage::NewTab {
                    pane_index: event_handler::pane_index_of(hwnd),
                }
            }
            Some(ItemAction::SelectTab(i)) => event_handler::select_tab(state, hwnd, *i),
        }
    };
    // Release the borrow before sending (the parent swaps the tab contents inside this
    // notification and reads this bar back).
    event_handler::send_to_parent(hwnd, message);
    true
}

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`).
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// Sends WinEvents if anything changed since the last notification. Assumed to be called after
/// every message.
pub(super) fn notify_changes(hwnd: HWND) {
    let (_, band) = visible_band(hwnd);
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let (on_screen, chevron_enabled) = item_states(state, band);
        let actions = item_actions(state.items.len(), state.geometry.overflow);
        let current = BarSignature {
            // Make **the order of exposed children itself** the version. With captions alone, the
            // value would not change when the 2 chevrons come and go with overflow (#1257), and
            // without `EVENT_OBJECT_REORDER` being sent assistive technology would keep holding
            // the old child id sequence.
            structure: structure_digest(state, &actions),
            // Tabs have no notion of availability (they can always be switched to). The + button
            // (#679) can always be pressed too. What changes is around horizontal scrolling
            // (#1257) — the availability of a chevron that reached an end, and the visibility of
            // tabs that come and go with scrolling. The **reported values themselves** are made
            // the version, so a mere resize or width compression does not flow, and a notification
            // goes out only when the appearance actually changes.
            states: bar::digest(on_screen.into_iter().chain(chevron_enabled)),
            // Larger by the attachments. If it disagrees with the snapshot's count, the
            // notification of an availability change no longer reaches the last child id.
            item_count: actions.len(),
            focused: state.selected_index,
            selected: state.selected_index,
            bar_focused: bar::has_focus(hwnd),
        };
        bar::events_for(current, &mut state.last_a11y)
    };
    // Release the borrow before sending. WinEvent hooks can run synchronously in-process, so even
    // if a client reads this bar back, the state is not borrowed twice.
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, right: i32) -> RECT {
        RECT {
            left,
            top: 0,
            right,
            bottom: 30,
        }
    }

    #[test]
    fn tabs_inside_the_bar_are_on_screen() {
        let client = rect(0, 200);
        assert!(intersects(client, rect(0, 100)));
        assert!(intersects(client, rect(100, 200)));
        // If it overlaps the right edge even slightly, it is visible.
        assert!(intersects(client, rect(199, 300)));
    }

    #[test]
    fn tabs_pushed_past_the_right_edge_are_not_on_screen() {
        // A tab beyond the viewport has only a layout and is invisible (it comes out when
        // scrolled, #1257). Judging by the existence of a rectangle would report it as "visible".
        let client = rect(0, 200);
        assert!(!intersects(client, rect(200, 300)));
        assert!(!intersects(client, rect(400, 500)));
        // The same for a tab scrolled left and out of the viewport.
        assert!(!intersects(client, rect(-120, -20)));
    }

    /// The visibility of a tab is decided by **the viewport, not the client rectangle** (#1257).
    ///
    /// A tab scrolled left and tucked behind a chevron overlaps the client rectangle, but drawing
    /// is clipped to the viewport so it is not visible. Judging by the client rectangle would
    /// leave assistive technology told "visible" while it does not appear on screen.
    #[test]
    fn a_tab_hidden_behind_the_chevron_is_reported_offscreen() {
        let client = rect(0, 200);
        // For the tab bar [0,200), the viewport excluding the chevrons is [45,160).
        let band = RECT {
            left: 45,
            right: 160,
            ..client
        };
        // A tab that overlaps only behind the left chevron.
        assert!(intersects(client, rect(-45, 45)), "it overlaps the tab bar");
        assert!(
            !intersects(band, rect(-45, 45)),
            "it is not in the viewport"
        );
        // The same on the right chevron side.
        assert!(intersects(client, rect(160, 250)));
        assert!(!intersects(band, rect(160, 250)));
        // If it overlaps the viewport even by 1px, it is visible.
        assert!(intersects(band, rect(-45, 46)));
        assert!(intersects(band, rect(159, 250)));
    }

    fn tab_item(
        caption: &str,
        color: Option<crate::domain::tag::TagColor>,
    ) -> super::super::state::TabItem {
        super::super::state::TabItem {
            caption: caption.to_string(),
            icon: None,
            loading: false,
            locked: false,
            color,
        }
    }

    /// The accessible name of a colored tab includes the color name (#1437).
    #[test]
    fn colored_tab_name_includes_the_color_name() {
        let item = tab_item("Work", Some(crate::domain::tag::TagColor::Red));
        let name = tab_display_name(&item);
        assert!(name.starts_with("Work"));
        assert_ne!(name, "Work", "no color name attached: {name}");
    }

    /// An uncolored tab is just the caption as before.
    #[test]
    fn uncolored_tab_name_is_just_the_caption() {
        let item = tab_item("Work", None);
        assert_eq!(tab_display_name(&item), "Work");
    }

    /// Even when only the color changes, the notification's structure version (digest) must change
    /// — otherwise `EVENT_OBJECT_REORDER` is not sent, and assistive technology keeps holding the
    /// old color name.
    #[test]
    fn digest_changes_when_only_the_color_changes() {
        let plain = tab_item("Work", None);
        let blue = tab_item("Work", Some(crate::domain::tag::TagColor::Blue));
        let uncolored = bar::digest(std::iter::once(tab_digest_key(&plain)));
        let colored = bar::digest(std::iter::once(tab_digest_key(&blue)));
        assert_ne!(uncolored, colored);
    }

    /// The version of the order changes with only a language switch (`apply_accessible_name`
    /// advances the version) — color names are translated in the current locale, so the name
    /// changes while the caption and the color stay the same (#1437 PR review P2).
    #[test]
    fn structure_digest_changes_when_only_the_locale_epoch_advances() {
        let state = super::super::state::TabState {
            items: vec![tab_item("Work", Some(crate::domain::tag::TagColor::Blue))],
            ..Default::default()
        };
        let actions = item_actions(state.items.len(), false);
        let before = structure_digest(&state, &actions);
        assert_eq!(
            before,
            structure_digest(&state, &actions),
            "the same input gives the same version"
        );
        state.locale_epoch.set(state.locale_epoch.get() + 1);
        assert_ne!(before, structure_digest(&state, &actions));
    }

    /// The last item is the + button, and there is nothing beyond it (#679).
    #[test]
    fn the_last_item_is_the_new_tab_button() {
        let actions = item_actions(3, false);
        assert_eq!(actions[0], ItemAction::SelectTab(0));
        assert_eq!(actions[2], ItemAction::SelectTab(2));
        assert_eq!(actions[3], ItemAction::NewTab);
        assert_eq!(actions.len(), 4, "nothing beyond the +");
    }

    /// While overflowing, the 2 chevrons come after the + (#1257).
    ///
    /// The count is also used for the notification version (`item_count`), so if it drifts here
    /// an availability change no longer reaches the last child id.
    #[test]
    fn the_scroll_chevrons_appear_only_while_the_strip_overflows() {
        let actions = item_actions(3, true);
        assert_eq!(
            actions,
            vec![
                ItemAction::SelectTab(0),
                ItemAction::SelectTab(1),
                ItemAction::SelectTab(2),
                ItemAction::NewTab,
                ItemAction::Scroll(ScrollDir::Left),
                ItemAction::Scroll(ScrollDir::Right),
            ]
        );
        assert_eq!(
            item_actions(3, false).len(),
            4,
            "not shown when nothing overflows"
        );
    }

    /// Even with no tabs at all, the + exists (`Pane` always holds one, but the exposing side does
    /// not assume it).
    #[test]
    fn a_bar_without_tabs_still_offers_the_new_tab_button() {
        assert_eq!(item_actions(0, false), vec![ItemAction::NewTab]);
    }

    /// The rectangle handed to assistive technology is clipped to the viewport (#1257, PR#1265
    /// review comment).
    ///
    /// The common provider's `accHitTest` scans items **from the start**, and tabs come before the
    /// attachments. If handed without clipping, a tab with only part of it left behind a chevron is
    /// hit before the chevron.
    #[test]
    fn the_rect_handed_to_assistive_tech_stops_at_the_viewport() {
        let band = RECT {
            left: 45,
            top: 0,
            right: 160,
            bottom: 30,
        };

        // Entirely inside the viewport passes through as is.
        assert_eq!(clip_to_band(rect(60, 140), band), rect(60, 140));

        // The parts sticking out to the left and right are dropped.
        assert_eq!(clip_to_band(rect(-20, 90), band), rect(45, 90));
        assert_eq!(clip_to_band(rect(120, 250), band), rect(120, 160));

        // A tab that does not overlap the viewport gets width 0 = it cannot win a `PtInRect`
        // (making it `None` would let the provider fall back to the whole bar, so hand over a
        // collapsed rectangle).
        let hidden = clip_to_band(rect(-120, -20), band);
        assert_eq!(hidden.right - hidden.left, 0);
        assert!(hidden.left >= band.left && hidden.right <= band.right);
        let hidden = clip_to_band(rect(200, 300), band);
        assert_eq!(hidden.right - hidden.left, 0);

        // Even with a collapsed viewport the rectangle does not invert (it is also the panic
        // condition of `clamp`).
        let empty = RECT {
            left: 60,
            right: 40,
            ..band
        };
        let clipped = clip_to_band(rect(0, 100), empty);
        assert!(clipped.left <= clipped.right && clipped.top <= clipped.bottom);
    }

    /// If the order of exposed children changes with the presence of overflow, `structure` changes
    /// too (#1257, PR#1265).
    ///
    /// With a version of captions only, `EVENT_OBJECT_REORDER` is not sent when the 2 chevrons come
    /// and go, and assistive technology keeps holding the old child id sequence.
    #[test]
    fn the_structure_signature_notices_the_chevrons_coming_and_going() {
        let captions = ["A", "B", "C"];
        let structure =
            |overflow: bool| {
                bar::digest(item_actions(captions.len(), overflow).iter().map(
                    |action| match action {
                        ItemAction::SelectTab(i) => captions[*i],
                        ItemAction::NewTab => "\u{0}new-tab",
                        ItemAction::Scroll(ScrollDir::Left) => "\u{0}scroll-left",
                        ItemAction::Scroll(ScrollDir::Right) => "\u{0}scroll-right",
                    },
                ))
            };
        assert_ne!(
            structure(true),
            structure(false),
            "same version although the chevrons come and go = no reorder is sent"
        );
    }

    #[test]
    fn an_empty_bar_shows_nothing() {
        // Before a resize the client width can be 0. In that case every tab is off screen.
        let client = rect(0, 0);
        assert!(!intersects(client, rect(0, 100)));
    }
}
