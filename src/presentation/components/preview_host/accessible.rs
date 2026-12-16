//! Exposes the tab bar and the tag chips of the details pane to assistive technology (#2612).
//!
//! The COM conventions, the child id rules and the sending of WinEvents belong to
//! [`accessibility::bar`](crate::presentation::accessibility::bar). All this module does is
//! enumerate "which items are lined up right now, in what state".
//!
//! Its own provider is returned **only while the [Details] tab is shown**. The host of the
//! [Preview] tab has child windows (the body EDIT, the find bar, the handler's holder), and
//! returning its own provider would make them disappear from the MSAA tree, so `WM_GETOBJECT` is
//! passed on to `DefWindowProcW` as before. The scroll bar of the [Details] tab (#3382) is a child
//! window too and is not listed for the same reason; like the rows it scrolls, it is not exposed.
//!
//! The child id follows the **declaration order** ([`item_kinds`]). The placement of the chips
//! moves with the width of the pane, so if the placement order were the child id, merely changing
//! the width would make the assistive technology's cache point at a different button. A chip that
//! has dropped out of the placement is reported as `OFFSCREEN` and keeps its action (open / remove
//! is posted by tag ID, so it can run even when off screen).

use super::info_view::{self, ChipKind, ChipRect, InfoTagSection};
use super::{CLASS_NAME, HostState, post_info_pane_chip, post_info_pane_select};
use crate::domain::config::SidePaneTab;
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput, PendingEvents,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PANE, ROLE_SYSTEM_PUSHBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// The entry through which this bar's implementation is handed to the common provider.
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: Some(focus_item),
};

/// The kind of item a child id points at.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ItemKind {
    /// A tab of the tab bar.
    Tab(SidePaneTab),
    /// The chip body (open) of the tag at the index in `InfoTagSection::tags`.
    Chip(usize),
    /// The "×" (remove) of the same tag. Only for `removable` tags.
    Remove(usize),
    /// The trailing "+" (add a tag).
    Add,
}

/// The list of exposed items (declaration order). **The enumeration, the default actions and the
/// counts are all built from here.**
///
/// Two tabs, a chip per tag (and a "×" if it can be removed), and a "+" at the end if there is a
/// tag section. It does not depend on the placement.
fn item_kinds(section: Option<&InfoTagSection>) -> Vec<ItemKind> {
    let mut kinds = vec![
        ItemKind::Tab(SidePaneTab::Details),
        ItemKind::Tab(SidePaneTab::Preview),
    ];
    if let Some(section) = section {
        for (i, tag) in section.tags.iter().enumerate() {
            kinds.push(ItemKind::Chip(i));
            if tag.removable {
                kinds.push(ItemKind::Remove(i));
            }
        }
        kinds.push(ItemKind::Add);
    }
    kinds
}

/// The kind in the chip placement that corresponds to an item. `None` for a tab.
fn chip_kind_of(kind: ItemKind) -> Option<ChipKind> {
    match kind {
        ItemKind::Tab(_) => None,
        ItemKind::Chip(i) => Some(ChipKind::Open(i)),
        ItemKind::Remove(i) => Some(ChipKind::Remove(i)),
        ItemKind::Add => Some(ChipKind::Add),
    }
}

/// The index of the item that corresponds to the stop selected by key. `None` if there is no stop.
///
/// `chip_focus` is clamped to the number of stops every time it is used (the same rule as the
/// host's key handling).
fn focused_item(kinds: &[ItemKind], stops: &[ChipRect], chip_focus: usize) -> Option<usize> {
    let stop = stops.get(chip_focus.min(stops.len().checked_sub(1)?))?;
    let target = match stop.kind {
        ChipKind::Open(i) => ItemKind::Chip(i),
        ChipKind::Add => ItemKind::Add,
        // The "×" is not a key stop (`chip_stops` excludes it).
        ChipKind::Remove(_) => return None,
    };
    kinds.iter().position(|k| *k == target)
}

/// The position of the key stop that corresponds to item `index` (the inverse of
/// [`focused_item`]). `None` for an item that is not a stop (a tab, the "×", a chip that dropped
/// out of the placement).
fn focus_stop_of(kinds: &[ItemKind], stops: &[ChipRect], index: usize) -> Option<usize> {
    let want = match kinds.get(index)? {
        ItemKind::Chip(i) => ChipKind::Open(*i),
        ItemKind::Add => ChipKind::Add,
        ItemKind::Tab(_) | ItemKind::Remove(_) => return None,
    };
    stops.iter().position(|c| c.kind == want)
}

/// The state of a live host. `None` if it is already gone.
///
/// # Safety
///
/// Assumes a single UI thread and no re-entrancy, and is used only in short scopes.
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState).as_mut() }
}

/// The list of items and the placement and focus of each, derived from the current state.
struct Gathered {
    kinds: Vec<ItemKind>,
    /// The on-screen rectangles, 1:1 with `kinds`. `None` if not in the placement.
    placed: Vec<Option<RECT>>,
    /// The item selected by key.
    focused: Option<usize>,
}

/// Builds a [`Gathered`] from the state of the Details tab. The chip placement (`GetDC`) is
/// measured only when there is a tag section.
fn gather(hwnd: HWND, state: &HostState) -> Gathered {
    let section = state.info.as_ref().and_then(|info| info.tags.as_ref());
    let kinds = item_kinds(section);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let tabs = info_view::tab_rects(&client, state.dpi);
    let layout = if section.is_some() {
        unsafe { info_view::chip_layout(hwnd, &client, state) }
    } else {
        None
    };
    let placed = kinds
        .iter()
        .map(|kind| match kind {
            ItemKind::Tab(tab) => tabs.iter().find(|(t, _)| t == tab).map(|(_, rc)| *rc),
            other => {
                let want = chip_kind_of(*other)?;
                layout
                    .as_ref()?
                    .iter()
                    .find(|c| c.kind == want)
                    .map(|c| c.rect)
            }
        })
        .collect();
    let focused = layout
        .as_ref()
        .and_then(|layout| focused_item(&kinds, &info_view::chip_stops(layout), state.chip_focus));
    Gathered {
        kinds,
        placed,
        focused,
    }
}

/// The values needed to assemble one item that do not depend on the item.
#[derive(Copy, Clone)]
struct ItemContext {
    current_tab: SidePaneTab,
    focused: bool,
    bar_focused: bool,
    bar_visible: bool,
}

/// The display name of an item. Only the "×" gets wording that differs per language.
fn item_name(kind: ItemKind, state: &HostState) -> String {
    let tag_name = |i: usize| {
        state
            .info
            .as_ref()
            .and_then(|info| info.tags.as_ref())
            .and_then(|section| section.tags.get(i))
            .map_or("", |tag| tag.name.as_str())
    };
    match kind {
        ItemKind::Tab(SidePaneTab::Details) => state.tab_labels.0.clone(),
        ItemKind::Tab(SidePaneTab::Preview) => state.tab_labels.1.clone(),
        ItemKind::Chip(i) => tag_name(i).to_string(),
        ItemKind::Remove(i) => crate::fl!("acc-name-info-tag-remove", name = tag_name(i)),
        ItemKind::Add => crate::fl!("acc-name-info-tag-add"),
    }
}

/// The [`BarItem`] for one item. If `placed` is `None` (dropped out of the placement) it is
/// `OFFSCREEN` with no rectangle, but stays available and keeps its action.
fn build_item(kind: ItemKind, name: String, placed: Option<RECT>, ctx: ItemContext) -> BarItem {
    let (role, action) = match kind {
        ItemKind::Tab(_) => (ROLE_SYSTEM_PAGETAB, crate::fl!("acc-action-switch")),
        ItemKind::Chip(_) => (ROLE_SYSTEM_PUSHBUTTON, crate::fl!("acc-action-open")),
        ItemKind::Remove(_) | ItemKind::Add => {
            (ROLE_SYSTEM_PUSHBUTTON, crate::fl!("acc-action-press"))
        }
    };
    let input = match kind {
        ItemKind::Tab(tab) => ItemStateInput {
            selectable: true,
            selected: tab == ctx.current_tab,
            ..Default::default()
        },
        // The "×" is not a key stop (removal is by Delete), so focusable is not set.
        ItemKind::Remove(_) => ItemStateInput::default(),
        // A chip that dropped out of the placement is not a stop (`chip_stops`) = it cannot be
        // selected by key either, so it does not claim FOCUSABLE. If it did, assistive
        // technology would interpret it as being able to move focus there.
        ItemKind::Chip(_) | ItemKind::Add => ItemStateInput {
            focusable: placed.is_some(),
            focused: ctx.focused,
            ..Default::default()
        },
    };
    BarItem {
        name,
        role,
        state: bar::item_state(ItemStateInput {
            bar_focused: ctx.bar_focused,
            available: true,
            on_screen: placed.is_some(),
            bar_visible: ctx.bar_visible,
            ..input
        }),
        rect: placed,
        action: Some(action),
    }
}

/// Enumerates the items lined up right now. `None` except on the [Details] tab (left to the
/// default standard object).
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    if state.tab != SidePaneTab::Details {
        return None;
    }
    let gathered = gather(hwnd, state);
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let items = gathered
        .kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let ctx = ItemContext {
                current_tab: state.tab,
                focused: gathered.focused == Some(index),
                bar_focused,
                bar_visible,
            };
            build_item(*kind, item_name(*kind, state), gathered.placed[index], ctx)
        })
        .collect();
    Some(BarSnapshot {
        role: ROLE_SYSTEM_PANE,
        extra_state: 0,
        focus_authority: None,
        items,
    })
}

/// Runs the default action of the item at display order `index`. Post only (no synchronous
/// send).
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if state.tab != SidePaneTab::Details {
        return false;
    }
    let gathered = gather(hwnd, state);
    let Some(kind) = gathered.kinds.get(index).copied() else {
        return false;
    };
    match kind {
        ItemKind::Tab(tab) => {
            if tab != state.tab {
                post_info_pane_select(hwnd, tab);
            }
            true
        }
        other => {
            let Some(chip_kind) = chip_kind_of(other) else {
                return false;
            };
            // Even if it dropped out of the placement, it can run because it is posted by tag ID.
            let rect = gathered.placed[index].unwrap_or_default();
            post_info_pane_chip(
                hwnd,
                state,
                ChipRect {
                    kind: chip_kind,
                    rect,
                },
            );
            true
        }
    }
}

/// Assistive technology's `accSelect(TAKEFOCUS)`: moves the key selection position
/// (`chip_focus`) to item `index`. `false` for an item that is not a stop. The notification after
/// the frame is repainted (`WM_PAINT`) sends FOCUS.
fn focus_item(hwnd: HWND, index: usize) -> bool {
    let Some(state) = (unsafe { live_state(hwnd) }) else {
        return false;
    };
    if state.tab != SidePaneTab::Details {
        return false;
    }
    let kinds = item_kinds(state.info.as_ref().and_then(|info| info.tags.as_ref()));
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let Some(layout) = (unsafe { info_view::chip_layout(hwnd, &client, state) }) else {
        return false;
    };
    let Some(pos) = focus_stop_of(&kinds, &info_view::chip_stops(&layout), index) else {
        return false;
    };
    state.chip_focus = pos;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
    }
    true
}

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`).
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// The fixed signature while the [Preview] tab is shown. Its structure version always differs from
/// that of [Details] (which always has 2 or more items), so switching sets `reorder`.
fn preview_signature() -> BarSignature {
    BarSignature {
        structure: bar::digest(std::iter::empty::<u8>()),
        ..Default::default()
    }
}

/// The signature of the [Details] tab.
fn details_signature(hwnd: HWND, state: &HostState) -> BarSignature {
    let gathered = gather(hwnd, state);
    // The sequence of names is reduced to a digest from material that does not depend on the
    // language (the "×" uses the corresponding tag name). A language switch changes the tab
    // headings (`tab_labels`), so it also shows up in the structure version.
    let names = gathered.kinds.iter().map(|kind| {
        let name = match kind {
            ItemKind::Remove(_) | ItemKind::Add => String::new(),
            other => item_name(*other, state),
        };
        (kind_tag(*kind), name)
    });
    BarSignature {
        structure: bar::digest(names),
        states: bar::digest(gathered.placed.iter().map(Option::is_some)),
        item_count: gathered.kinds.len(),
        focused: gathered.focused,
        selected: gathered
            .kinds
            .iter()
            .position(|k| *k == ItemKind::Tab(state.tab)),
        bar_focused: bar::has_focus(hwnd),
    }
}

/// An identifier for the digest that distinguishes kinds (including the tag index).
fn kind_tag(kind: ItemKind) -> (u8, usize) {
    match kind {
        ItemKind::Tab(SidePaneTab::Details) => (0, 0),
        ItemKind::Tab(SidePaneTab::Preview) => (1, 0),
        ItemKind::Chip(i) => (2, i),
        ItemKind::Remove(i) => (3, i),
        ItemKind::Add => (4, 0),
    }
}

/// Limits the events emitted when entering the [Preview] side to `reorder` only.
///
/// While [Preview] is shown no provider is returned and the standard object is used, so notifying
/// selection, focus and state changes of items with the Details side's child ids would point at
/// nothing.
fn filter_for_tab(events: PendingEvents, tab: SidePaneTab) -> PendingEvents {
    match tab {
        SidePaneTab::Details => events,
        SidePaneTab::Preview => PendingEvents {
            reorder: events.reorder,
            ..Default::default()
        },
    }
}

/// Sends WinEvents if anything changed since the previous notification. Assumed to be called after
/// every message.
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let current = match state.tab {
            SidePaneTab::Details => details_signature(hwnd, state),
            SidePaneTab::Preview => preview_signature(),
        };
        let events = bar::events_for(current, &mut state.last_a11y);
        filter_for_tab(events, state.tab)
    };
    // Send after releasing the borrow. A WinEvent hook can run synchronously in-process, so even
    // if a client reads this host back, the state is not borrowed twice.
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::SidePaneTab;
    use crate::presentation::components::preview_host::{InfoTag, InfoView, PreviewHost};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::{
        STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_OFFSCREEN, STATE_SYSTEM_UNAVAILABLE,
    };
    use windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_SELECTED;

    fn tag(id: &str, name: &str, removable: bool) -> InfoTag {
        InfoTag {
            id: id.into(),
            name: name.into(),
            color: None,
            removable,
        }
    }

    fn section(tags: Vec<InfoTag>) -> InfoTagSection {
        InfoTagSection {
            heading: "Tags".into(),
            none_label: "none".into(),
            add_label: "+".into(),
            more_label: |n| format!("{n} more"),
            tags,
        }
    }

    fn stop(kind: ChipKind) -> ChipRect {
        ChipRect {
            kind,
            rect: RECT::default(),
        }
    }

    fn ctx() -> ItemContext {
        ItemContext {
            current_tab: SidePaneTab::Details,
            focused: false,
            bar_focused: true,
            bar_visible: true,
        }
    }

    #[test]
    fn items_follow_declaration_order_not_layout() {
        let s = section(vec![tag("a", "alpha", true), tag("b", "beta", false)]);
        assert_eq!(
            item_kinds(Some(&s)),
            vec![
                ItemKind::Tab(SidePaneTab::Details),
                ItemKind::Tab(SidePaneTab::Preview),
                ItemKind::Chip(0),
                ItemKind::Remove(0),
                ItemKind::Chip(1),
                ItemKind::Add,
            ]
        );
        // Without a tag section there are only the two tabs.
        assert_eq!(
            item_kinds(None),
            vec![
                ItemKind::Tab(SidePaneTab::Details),
                ItemKind::Tab(SidePaneTab::Preview)
            ]
        );
        // Even with 0 tags the "+" remains.
        assert_eq!(
            item_kinds(Some(&section(vec![]))).last(),
            Some(&ItemKind::Add)
        );
    }

    #[test]
    fn remove_item_only_for_removable_tags() {
        let s = section(vec![tag("a", "a", false), tag("b", "b", true)]);
        let kinds = item_kinds(Some(&s));
        assert!(!kinds.contains(&ItemKind::Remove(0)));
        assert!(kinds.contains(&ItemKind::Remove(1)));
    }

    #[test]
    fn dropped_chip_is_offscreen_but_still_invocable() {
        let item = build_item(ItemKind::Chip(0), "alpha".into(), None, ctx());
        assert_ne!(item.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(item.state & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert!(item.action.is_some());
        assert!(item.rect.is_none());
        // It is not a stop (cannot be selected by key), so it does not claim FOCUSABLE.
        assert_eq!(item.state & STATE_SYSTEM_FOCUSABLE.0, 0);
        let remove = build_item(ItemKind::Remove(0), "x".into(), None, ctx());
        assert_ne!(remove.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert!(remove.action.is_some());
        // If it is in the placement it is not OFFSCREEN.
        let placed = build_item(
            ItemKind::Chip(0),
            "alpha".into(),
            Some(RECT::default()),
            ctx(),
        );
        assert_eq!(placed.state & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_ne!(placed.state & STATE_SYSTEM_FOCUSABLE.0, 0);
    }

    #[test]
    fn chip_focus_maps_to_the_chip_item() {
        let s = section(vec![tag("a", "alpha", true), tag("b", "beta", false)]);
        let kinds = item_kinds(Some(&s));
        let stops = [
            stop(ChipKind::Open(0)),
            stop(ChipKind::Open(1)),
            stop(ChipKind::Add),
        ];
        let add = kinds.iter().position(|k| *k == ItemKind::Add);
        assert_eq!(focused_item(&kinds, &stops, 2), add);
        assert_eq!(focused_item(&kinds, &stops, 9), add);
        assert_eq!(
            focused_item(&kinds, &stops, 1),
            kinds.iter().position(|k| *k == ItemKind::Chip(1))
        );
        assert_eq!(focused_item(&kinds, &[], 0), None);
    }

    /// The destination of `accSelect(TAKEFOCUS)` (review P2 of PR#2617). It maps an item to the
    /// position of a stop and round-trips with [`focused_item`]. An item that is not a stop is
    /// rejected.
    #[test]
    fn take_focus_maps_items_to_key_stops() {
        let s = section(vec![
            tag("a", "alpha", true),
            tag("b", "beta", false),
            tag("c", "gamma", false),
        ]);
        let kinds = item_kinds(Some(&s));
        // Tag c (index 2) is assumed to have dropped out of the placement.
        let stops = [
            stop(ChipKind::Open(0)),
            stop(ChipKind::Open(1)),
            stop(ChipKind::Add),
        ];
        let at = |k: ItemKind| kinds.iter().position(|x| *x == k).unwrap();
        assert_eq!(
            focus_stop_of(&kinds, &stops, at(ItemKind::Chip(1))),
            Some(1)
        );
        assert_eq!(focus_stop_of(&kinds, &stops, at(ItemKind::Add)), Some(2));
        for k in [
            ItemKind::Tab(SidePaneTab::Details),
            ItemKind::Remove(0),
            ItemKind::Chip(2),
        ] {
            assert_eq!(focus_stop_of(&kinds, &stops, at(k)), None, "{k:?}");
        }
        assert_eq!(focus_stop_of(&kinds, &stops, 99), None);
        for k in [ItemKind::Chip(0), ItemKind::Chip(1), ItemKind::Add] {
            let pos = focus_stop_of(&kinds, &stops, at(k)).unwrap();
            assert_eq!(focused_item(&kinds, &stops, pos), Some(at(k)), "{k:?}");
        }
    }

    #[test]
    fn preview_tab_emits_only_reorder_on_switch() {
        let details = BarSignature {
            structure: bar::digest(["a", "b"].into_iter()),
            states: 7,
            item_count: 2,
            focused: Some(2),
            selected: Some(0),
            bar_focused: true,
        };
        let mut last = details;
        let events = bar::events_for(preview_signature(), &mut last);
        // With the plain difference, selection, focus and state change are also set.
        assert!(events.reorder && events.selection.is_some() && events.state_change.is_some());
        let filtered = filter_for_tab(events, SidePaneTab::Preview);
        assert_eq!(
            filtered,
            PendingEvents {
                reorder: true,
                ..Default::default()
            }
        );
        // On the Details side nothing is dropped.
        assert_eq!(filter_for_tab(events, SidePaneTab::Details), events);
    }

    const TEST_COLORS: crate::presentation::components::preview_host::PreviewColors =
        crate::presentation::components::preview_host::PreviewColors {
            bg: COLORREF(0x00FF_FFFF),
            text: COLORREF(0x0000_00FF),
            muted: COLORREF(0x0080_8080),
            border: COLORREF(0x0000_FF00),
            warning: COLORREF(0x0000_80FF),
            dark: false,
        };

    #[test]
    fn details_host_exposes_tabs_and_chips_and_preview_exposes_nothing() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, MoveWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        crate::tests::i18n::init_i18n();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("parent window");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("preview host");
        host.set_tab_labels("Details".into(), "Preview".into());
        host.set_info(
            Some(InfoView {
                title: "t".into(),
                rows: vec![],
                tags: Some(section(vec![
                    tag("a", "alpha", true),
                    tag("b", "beta", false),
                ])),
            }),
            0,
        );
        host.set_tab(SidePaneTab::Details);
        let hwnd = host.hwnd;
        unsafe {
            MoveWindow(hwnd, 0, 0, 300, 600, false).expect("resize");
        }

        let snap = snapshot(hwnd).expect("exposed on the Details tab");
        assert_eq!(snap.role, ROLE_SYSTEM_PANE);
        let names: Vec<&str> = snap.items.iter().map(|i| i.name.as_str()).collect();
        let remove_name = crate::fl!("acc-name-info-tag-remove", name = "alpha");
        let add_name = crate::fl!("acc-name-info-tag-add");
        assert_eq!(
            names,
            vec![
                "Details",
                "Preview",
                "alpha",
                remove_name.as_str(),
                "beta",
                add_name.as_str()
            ]
        );
        let roles: Vec<u32> = snap.items.iter().map(|i| i.role).collect();
        assert_eq!(
            roles,
            vec![
                ROLE_SYSTEM_PAGETAB,
                ROLE_SYSTEM_PAGETAB,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
                ROLE_SYSTEM_PUSHBUTTON,
            ]
        );
        assert_ne!(snap.items[0].state & STATE_SYSTEM_SELECTED, 0);
        assert_eq!(snap.items[1].state & STATE_SYSTEM_SELECTED, 0);
        assert!(snap.items.iter().all(|i| i.rect.is_some()));

        host.set_tab(SidePaneTab::Preview);
        assert!(snapshot(hwnd).is_none());
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// A property of the notification versions (#2612). The child id follows the declaration order,
    /// so **even when the width or height changes and a chip drops out of the placement,
    /// `structure` does not change and only `states` does** (STATECHANGE is enough, without
    /// emitting REORDER). If the placement were mixed into the material of the structure, the
    /// assistive technology's cache would be discarded every time the pane moves. Also, a move of
    /// the chip selection by key (`chip_focus`) must show up in `focused`.
    #[test]
    fn layout_changes_touch_states_not_structure_and_chip_focus_moves_focused() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, MoveWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("parent window");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("preview host");
        host.set_tab_labels("Details".into(), "Preview".into());
        let tags = (0..30)
            .map(|i| tag(&format!("t{i}"), &format!("tag-{i}"), i % 2 == 0))
            .collect();
        host.set_info(
            Some(InfoView {
                title: "t".into(),
                rows: vec![],
                tags: Some(section(tags)),
            }),
            0,
        );
        host.set_tab(SidePaneTab::Details);
        let hwnd = host.hwnd;
        let sig = || {
            let state = unsafe { live_state(hwnd) }.expect("live host");
            details_signature(hwnd, state)
        };

        unsafe { MoveWindow(hwnd, 0, 0, 400, 2000, false) }.expect("resize");
        let tall = sig();
        unsafe { MoveWindow(hwnd, 0, 0, 400, 160, false) }.expect("resize");
        let short = sig();
        assert_eq!(
            tall.structure, short.structure,
            "the placement does not move the structure version"
        );
        assert_eq!(tall.item_count, short.item_count);
        assert_ne!(
            tall.states, short.states,
            "a dropped chip shows up in the state version"
        );

        unsafe { MoveWindow(hwnd, 0, 0, 400, 2000, false) }.expect("resize");
        let first = sig().focused;
        unsafe { (*host.state).chip_focus = 1 };
        let second = sig().focused;
        assert!(first.is_some() && second.is_some());
        assert_ne!(
            first, second,
            "a move of the chip selection shows up in focused"
        );

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The pane's name follows the tab being shown (#2618). Right after creation it is [Preview],
    /// `set_tab` switches it, and the re-application on a locale switch (`apply_accessible_name`,
    /// #1667) also applies **the name of the current tab** — if it were re-applied with a fixed
    /// key, merely changing the language while [Details] is shown would revert to "Preview".
    /// `EVENT_OBJECT_NAMECHANGE` is sent only when the name actually changes (the same tab does
    /// not make the screen reader read it again).
    #[test]
    fn pane_name_follows_tab_and_survives_locale_reapply() {
        use crate::presentation::accessibility::{accessible_name, set_accessible_name};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        crate::tests::i18n::init_i18n();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("parent window");
        let mut host = PreviewHost::create(parent, TEST_COLORS).expect("preview host");
        let hwnd = host.hwnd;
        let preview = crate::fl!("acc-name-preview-pane");
        let details = crate::fl!("acc-name-info-pane");
        assert_ne!(preview, details);

        let sent = || super::super::NAME_CHANGES_SENT.with(|n| n.get());
        assert_eq!(accessible_name(hwnd), preview);
        // `set_tab` to the same tab (restore at startup, reopening) does not change the name, so
        // nothing is sent.
        let before = sent();
        host.set_tab(SidePaneTab::Preview);
        assert_eq!(sent(), before);
        host.set_tab(SidePaneTab::Details);
        assert_eq!(accessible_name(hwnd), details);
        assert_eq!(
            sent(),
            before + 1,
            "send NAMECHANGE once when the name changes"
        );
        host.set_tab(SidePaneTab::Details);
        assert_eq!(sent(), before + 1);

        // Create a state where the name of the old locale remains, and check that re-applying
        // returns it to the current tab's name.
        set_accessible_name(hwnd, "stale");
        host.apply_accessible_name();
        assert_eq!(accessible_name(hwnd), details);

        host.set_tab(SidePaneTab::Preview);
        assert_eq!(accessible_name(hwnd), preview);
        set_accessible_name(hwnd, "stale");
        host.apply_accessible_name();
        assert_eq!(accessible_name(hwnd), preview);

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }
}
