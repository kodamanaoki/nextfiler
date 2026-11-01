//! Exposes the items of the persistent bookmark folder bar (#1431) to assistive technology (using
//! the common parts of #1222).
//!
//! The exposure order is "all bookmarks → the "»"". The child id derives from the bookmark
//! index, and **buttons that did not fit and went into the "»" are also listed as
//! `OFFSCREEN`** — execution is sent by the bookmark index, so they can be opened even when
//! not on screen (the same idea as the collapsed ancestors of the breadcrumb). The "»" is
//! enabled only when there is overflow.

use super::CLASS_NAME;
use super::event_handler::activate;
use super::state::{FolderBarState, HitZone};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_BUTTONMENU, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};

const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// The item that exposure-order `index` points at. The position exactly at the number of
/// bookmarks is the "»".
fn zone_of(state: &FolderBarState, index: usize) -> Option<HitZone> {
    match index.cmp(&state.items.len()) {
        std::cmp::Ordering::Less => Some(HitZone::Button(index)),
        std::cmp::Ordering::Equal => Some(HitZone::Chevron),
        std::cmp::Ordering::Greater => None,
    }
}

unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut FolderBarState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FolderBarState).as_mut() }
}

fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let navigate = crate::fl!("acc-action-navigate");
    let expand = crate::fl!("acc-action-expand");
    let base = ItemStateInput {
        focusable: true,
        bar_visible,
        bar_focused,
        ..Default::default()
    };

    let mut items = Vec::with_capacity(state.items.len() + 1);
    for (index, item) in state.items.iter().enumerate() {
        let zone = HitZone::Button(index);
        let layout = state.layout_of(index);
        items.push(BarItem {
            name: item.label.clone(),
            role: ROLE_SYSTEM_PUSHBUTTON,
            state: bar::item_state(ItemStateInput {
                available: true,
                pressed: state.pressed == Some(zone),
                focused: state.focused == Some(zone),
                on_screen: layout.is_some(),
                ..base
            }),
            rect: layout.map(|l| l.rect),
            action: Some(navigate.clone()),
        });
    }
    let chevron = state.chevron_rect;
    items.push(BarItem {
        name: crate::fl!("folder-bar-overflow"),
        role: ROLE_SYSTEM_BUTTONMENU,
        state: bar::item_state(ItemStateInput {
            available: chevron.is_some(),
            pressed: state.pressed == Some(HitZone::Chevron),
            focused: state.focused == Some(HitZone::Chevron),
            on_screen: chevron.is_some(),
            ..base
        }) | STATE_SYSTEM_HASPOPUP,
        rect: chevron,
        action: chevron.is_some().then(|| expand.clone()),
    });

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        focus_authority: None,
        items,
    })
}

fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    match zone_of(state, index) {
        Some(HitZone::Chevron) if state.chevron_rect.is_none() => false,
        // It only posts, so it may be called while the borrow is held (the parent handles this
        // notification later).
        Some(zone) => {
            activate(state, hwnd, zone, false);
            true
        }
        None => false,
    }
}

pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let focused = state.focused.map(|z| match z {
            HitZone::Button(i) => i,
            HitZone::Chevron => state.items.len(),
        });
        let current = BarSignature {
            structure: bar::digest(state.items.iter().map(|i| i.label.as_str())),
            states: bar::digest(
                (0..state.items.len())
                    .map(|i| state.layout_of(i).is_some())
                    .chain(std::iter::once(state.chevron_rect.is_some())),
            ),
            item_count: state.items.len() + 1,
            focused,
            selected: None,
            bar_focused: bar::has_focus(hwnd),
        };
        bar::events_for(current, &mut state.last_a11y)
    };
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::FolderBarItem;

    #[test]
    fn the_chevron_follows_every_folder() {
        let mut state = FolderBarState::new();
        state.items = (0..3)
            .map(|i| FolderBarItem {
                label: format!("f{i}"),
                path: format!(r"C:\f{i}"),
            })
            .collect();
        assert_eq!(zone_of(&state, 0), Some(HitZone::Button(0)));
        assert_eq!(zone_of(&state, 2), Some(HitZone::Button(2)));
        assert_eq!(zone_of(&state, 3), Some(HitZone::Chevron));
        assert_eq!(zone_of(&state, 4), None);
    }
}
