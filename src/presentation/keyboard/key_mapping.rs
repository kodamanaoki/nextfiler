use super::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F10, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};

/// Determines whether it is a navigation key.
///
/// [`ListViewKeyHandler`] **passes the keys listed here through to the list's default behavior
/// by default**. This takes effect before the 3 lanes of [`should_handle_in_list_view`] (per
/// vkey, with the modifier fallback), so **a key that should have a command there must not be
/// listed here** (`F5` used to be here, and the refresh command did not respond · #1044).
///
/// **It is not a "key that never becomes a command"** (#1575). The keys listed here can also be
/// assigned in the exact-match lane of [`intercept_pass_through_key`] — only when the user has
/// explicitly assigned one binding for the modifiers being held and the focus, the pass-through
/// stops and the key is sent to dispatch. So, precisely, this is the set of "**keys that yield
/// unless there is an exact-match assignment**".
///
/// [`ListViewKeyHandler`]: super::handlers::list_view::ListViewKeyHandler
pub fn is_navigation_key(vkey: u16) -> bool {
    vkey == VK_UP.0
        || vkey == VK_DOWN.0
        || vkey == VK_LEFT.0
        || vkey == VK_RIGHT.0
        || vkey == VK_PRIOR.0
        || vkey == VK_NEXT.0
        || vkey == VK_SHIFT.0
        || vkey == VK_CONTROL.0
        || vkey == VK_MENU.0
        || vkey == VK_TAB.0
        || vkey == VK_RETURN.0
        || vkey == VK_BACK.0
}

/// The basic operation keys of the tree view.
///
/// As in the list, PageUp/Down are passed through to the default of ItemListView (moving the
/// focus by one page). If `should_handle_in_list_view` were made to intercept them, they would
/// be a no-op because `handler.rs` has no processing for them, and the behavior would be
/// asymmetric with the list.
///
/// As with [`is_navigation_key`], if there is an exact-match assignment,
/// [`intercept_pass_through_key`] turns it into an intercept (#1575).
pub fn is_tree_navigation_key(vkey: u16) -> bool {
    vkey == VK_UP.0
        || vkey == VK_DOWN.0
        || vkey == VK_LEFT.0
        || vkey == VK_RIGHT.0
        || vkey == VK_PRIOR.0
        || vkey == VK_NEXT.0
}

/// Whether it is a key of the **pass-through set** (#1575).
///
/// The control default (cursor movement, range selection, expand/collapse, page movement,
/// starting the menu bar) is the substance of the key, and this is the set of keys that yield it
/// **only when there is an exact-match assignment**. It consists of the keys listed in
/// [`is_navigation_key`] and `F10` (which Windows delivers as `WM_SYSKEYDOWN` as the key that
/// starts the menu bar).
///
/// For a key in this set, the intercept is decided by [`intercept_pass_through_key`] alone,
/// **regardless of the modifiers being held**. The other 4 lanes (the 3 of
/// [`should_handle_in_list_view`] and [`binding::intercept_alt_in_view`]) do not look at this
/// set.
///
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
pub fn is_pass_through_key(vkey: u16) -> bool {
    is_navigation_key(vkey) || vkey == VK_F10.0
}

/// Whether a key of the [pass-through set](is_pass_through_key) should be intercepted because
/// there is an assignment that **exactly matches** the modifiers being held and the `scope`
/// (#1575).
///
/// The only judgment looked up before the early return of the pass-through. Only a key that
/// becomes `true` here loses the control default. What the judgment does and "why it must be an
/// exact match" are written in [`binding::intercept_exact_in_view`].
///
/// **A key combined with `Alt` also passes through here.** The `WM_SYSKEYDOWN` route
/// ([`KeyEventFilter`]) looks up this one only for keys of the pass-through set, and does not
/// hand them to the per-vkey lane of [`binding::intercept_alt_in_view`]. If they were mixed, the
/// promise "the chord exactly as written, and only the focused side" would be broken only at the
/// `Alt` tier — if only `Alt+PageUp` is assigned, `Shift+Alt+PageUp` becomes the same command
/// through the modifier fallback, and a List-only assignment swallows even `Alt+←` on the tree
/// side.
///
/// [`binding::intercept_exact_in_view`]: super::binding::intercept_exact_in_view
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
/// [`KeyEventFilter`]: crate::presentation::key_event_filter
pub fn intercept_pass_through_key(
    vkey: u16,
    ctrl_pressed: bool,
    shift_pressed: bool,
    alt_pressed: bool,
    scope: super::binding::Scope,
) -> bool {
    super::binding::intercept_exact_in_view(
        super::binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: shift_pressed,
            alt: alt_pressed,
        },
        scope,
    )
}

/// Determines whether it is a key that should be processed as a command in the list view.
///
/// The intercept targets (those that suppress the control default and are sent to dispatch) are
/// derived from the chord -> Command ID binding table ([`binding::intercept_in_view`]) (#878).
/// This replaces the former hard-coded OR chain of about 30 keys. **The only keys listed
/// alongside are the ones that the special tier of dispatch actually processes** (the Omnibar
/// start keys `/`/`:`/`S`, and `Esc`). The start keys of the incremental search (a configurable
/// start modifier + letter, #1380) and the letters during a search are always intercepted.
///
/// A plain press of `Insert` / `F4` was also left listed alongside as a "suppress-only
/// reservation" by the replacement of #878, but **there was no processing at the forwarding
/// destination, and intercepting it while unassigned merely did nothing**, so it was removed in
/// #1576 (the same form as `End` returning to the pass-through in #1525). There is no default at
/// the pass-through destination either — `input::handle_keydown` of `ItemListView` looks only at
/// `Home` / `Space` / the navigation keys, and the tree (the Tree mode of the same
/// `ItemListView`, `input::handle_tree_keydown`) has no default for these 2 keys either. The only
/// thing that changes is when a heading has focus in the group view: `group_focus` clears the
/// heading focus as an "unrelated key" (it is treated like other unassigned keys such as `F6`).
/// With this, the intercept of this function is derived from the binding table, and follows
/// automatically when the default table grows or shrinks — the `free_keys` test of `binding`
/// (`free_keys_are_not_intercepted_in_views`) fixes "a chord listed in the free-key table is not
/// intercepted" by an equation, so if a listing of the same kind is added back, it fails there.
///
/// A `Shift` binding is looked up in [`binding::intercept_shift_in_view`] and a `Ctrl` binding in
/// [`binding::intercept_ctrl_in_view`], which are separate lanes, and **only while that modifier
/// is held** (#1574 / #1494). The point is to separate the lanes by the modifiers being held;
/// if they were mixed, even a plain press (the control default, or a different assignment written
/// on the plain-press side) would be taken. Conversely, without the lane itself, an assignment
/// dedicated to that modifier would not arrive unless the key has some other binding. An `Alt`
/// binding arrives as `WM_SYSKEYDOWN`, so it is not looked up here but by
/// [`KeyEventFilter`](crate::presentation::key_event_filter) in
/// [`binding::intercept_alt_in_view`].
///
/// **The lane without modifiers is looked up regardless of whether `Shift` is held.** If it were
/// narrowed by looking at `Shift` too, the modifier fallback would be cut off before the
/// intercept (`Shift+F5` in a state where only `F5` is assigned).
///
/// **Keys of the pass-through set (arrows / `PageUp` / `PageDown`) do not come here.** The
/// per-control handler looks up [`intercept_pass_through_key`] before this function, intercepts
/// there if there is an exact-match assignment, and otherwise passes through and finishes
/// (#1575).
///
/// `scope` is the focused view (list / tree). Only a `strict_scope` binding
/// (`[keybindings.list]` / `[keybindings.tree]`, #1351) stops being intercepted in the opposite
/// view.
///
/// [`binding::intercept_in_view`]: super::binding::intercept_in_view
/// [`binding::intercept_shift_in_view`]: super::binding::intercept_shift_in_view
/// [`binding::intercept_ctrl_in_view`]: super::binding::intercept_ctrl_in_view
/// [`binding::intercept_alt_in_view`]: super::binding::intercept_alt_in_view
pub fn should_handle_in_list_view(
    vkey: u16,
    ctrl_pressed: bool,
    shift_pressed: bool,
    alt_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
    scope: super::binding::Scope,
) -> bool {
    should_handle_in_list_view_with(
        super::binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: shift_pressed,
            alt: alt_pressed,
        },
        is_alpha,
        is_searching,
        super::binding::isearch_keys(),
        scope,
    )
}

/// The body of [`should_handle_in_list_view`]. A pure-function version that takes the effective
/// start modifier `keys` as an argument (#1380; because the global
/// [`binding::isearch_keys`] cannot be swapped from tests). The modifiers being held and the
/// virtual key are received together as `chord`.
fn should_handle_in_list_view_with(
    chord: super::binding::Chord,
    is_alpha: bool,
    is_searching: bool,
    keys: super::binding::IncrementalSearchKeys,
    scope: super::binding::Scope,
) -> bool {
    let super::binding::Chord {
        key: vkey,
        ctrl: ctrl_pressed,
        shift: shift_pressed,
        ..
    } = chord;

    // A command key that has a binding without modifiers in the binding table. It is looked up
    // also while Shift is held (because `Shift+F5` falls to `F5` through the modifier fallback).
    //
    // **It is not looked up for `Ctrl`+letter** (#2585). `Ctrl`+letter does not fall back to the
    // plain letter (`binding::relaxations`), so even if it were intercepted here, nothing would
    // happen at the forwarding destination and it would merely be swallowed. An assignment of
    // `Ctrl`+letter is picked up by the `Ctrl` lane below.
    if !(ctrl_pressed && is_alpha) && super::binding::intercept_in_view(vkey, scope) {
        return true;
    }

    // A command key that has a Shift-only binding (#1494). It is not looked up unless Shift is
    // held, so a plain press passes through to the control default, as in the judgment above.
    if shift_pressed && super::binding::intercept_shift_in_view(vkey, scope) {
        return true;
    }

    // A command key that has a Ctrl binding (#1574). It is not looked up unless Ctrl is held, so
    // a plain press passes through to the control default, as in the judgment above.
    if ctrl_pressed && super::binding::intercept_ctrl_in_view(vkey, scope) {
        return true;
    }

    // Special-tier keys outside the table. The Omnibar start keys ('/'/':'/'S') and Esc are
    // processed on the special tier of dispatch. If a "key with no processing at the forwarding
    // destination" is added here, it becomes a dead key that produces not even the control
    // default while unassigned (Insert/F4, removed in #1576, were that form). The 3 Omnibar start
    // keys are not looked up when combined with `Ctrl`, because the special tier does not look at
    // `Ctrl` combinations (this prevents `Ctrl+S`, which left the reservation in #2585, from
    // becoming a dead key).
    if (!ctrl_pressed && matches!(vkey, KEY_SLASH | KEY_COLON | KEY_S)) || vkey == VK_ESCAPE.0 {
        return true;
    }

    // The start keys of the incremental search
    // (a configurable start modifier + letter, #1380).
    if is_alpha && keys.direction(chord).is_some() {
        return true;
    }

    // A-Z during the search mode
    if is_searching && is_alpha {
        return true;
    }

    false
}

/// Determines whether it is a key that should be processed as a command in the tree view.
pub fn should_handle_in_tree_view(
    vkey: u16,
    ctrl_pressed: bool,
    shift_pressed: bool,
    alt_pressed: bool,
    is_alpha: bool,
    is_searching: bool,
) -> bool {
    // Use the same logic as the list view, with the tree's scope
    should_handle_in_list_view(
        vkey,
        ctrl_pressed,
        shift_pressed,
        alt_pressed,
        is_alpha,
        is_searching,
        super::binding::Scope::Tree,
    )
}

#[cfg(test)]
mod tests {
    use super::super::binding::Scope;
    use super::*;
    // VKs that the body no longer references after the derivation from the binding table, but
    // that the test assertions use.
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_SPACE};

    #[test]
    fn test_is_navigation_key() {
        assert!(is_navigation_key(VK_UP.0));
        assert!(is_navigation_key(VK_DOWN.0));
        assert!(is_navigation_key(VK_RETURN.0));
        assert!(!is_navigation_key(KEY_A));
    }

    /// `F5` is the real binding of the refresh command (#1044). If it were put back into the
    /// pass-through set, it would take effect before the binding and refresh would not respond,
    /// so this pins it down.
    #[test]
    fn test_f5_is_not_a_navigation_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F5;
        assert!(!is_navigation_key(VK_F5.0));
        assert!(should_handle_in_list_view(
            VK_F5.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            VK_F5.0, false, false, false, false, false
        ));
    }

    #[test]
    fn test_is_tree_navigation_key() {
        assert!(is_tree_navigation_key(VK_UP.0));
        assert!(is_tree_navigation_key(VK_LEFT.0));
        // As in the list, PageUp/Down are passed through to the component default (page movement).
        assert!(is_tree_navigation_key(VK_PRIOR.0));
        assert!(is_tree_navigation_key(VK_NEXT.0));
        assert!(!is_tree_navigation_key(VK_RETURN.0));
    }

    #[test]
    fn test_should_handle_in_list_view_page_keys_pass_through() {
        // PageUp/Down are passed through by is_(tree_)navigation_key in both the list and the
        // tree, so they are not intercepted as commands (if intercepted, handler.rs has no
        // processing for them and they would be a no-op).
        assert!(!should_handle_in_list_view(
            VK_PRIOR.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view(
            VK_NEXT.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
    }

    /// A key with a `Ctrl` binding is intercepted **only while `Ctrl` is held** (#1574).
    ///
    /// In the default table, only the 4 tab-operation keys have a `Ctrl`-only binding, so they are
    /// taken as the representatives (on a real machine `GlobalKeyHandler` consumes these 4
    /// beforehand, so the behavior does not change even if this becomes true. The real point is
    /// that a `Ctrl`-only assignment the user wrote in `[keybindings]` now arrives, and that is
    /// covered by
    /// `binding_a_ctrl_only_chord_reaches_dispatch_without_swallowing_the_plain_key` of `merge`).
    ///
    /// If the `ctrl_pressed` gate is removed, a plain press of `PageUp` / `PageDown` loses the
    /// control default's page movement — the assert in the lower part catches that mutation.
    #[test]
    fn test_should_handle_in_list_view_ctrl_only_bindings() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};
        for vkey in [VK_PRIOR.0, VK_NEXT.0, VK_INSERT.0, VK_F4.0] {
            assert!(
                should_handle_in_list_view(vkey, true, false, false, false, false, Scope::List),
                "Ctrl+{vkey:#x} should be intercepted"
            );
        }
        // A plain press passes through to the control default as before. `Insert` / `F4` had their
        // hard-coded listing removed in #1576, so all 4 keys with a Ctrl-only binding now take
        // this form.
        for vkey in [VK_PRIOR.0, VK_NEXT.0, VK_INSERT.0, VK_F4.0] {
            assert!(
                !should_handle_in_list_view(vkey, false, false, false, false, false, Scope::List),
                "a plain press of {vkey:#x} should pass through"
            );
        }
        // A free key without a Ctrl binding is not intercepted even if Ctrl is held (it is not a
        // letter, so it does not get on the incremental search route either). `F6` became the
        // default key of `focus-other-pane` in #1404, so the representative unbound key was moved
        // to `F7`.
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        assert!(!should_handle_in_list_view(
            VK_F7.0,
            true,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
    }

    #[test]
    fn test_should_handle_in_list_view() {
        // Space key
        assert!(should_handle_in_list_view(
            VK_SPACE.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));

        // Command key (e.g. 'K' for MakeDir)
        assert!(should_handle_in_list_view(
            KEY_K,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Shift + Alpha (Start search, #2585)
        assert!(should_handle_in_list_view(
            KEY_F,
            false,
            true,
            false,
            true,
            false,
            Scope::List,
        ));

        // Ctrl + Alpha without a binding does not start a search and is not intercepted (#2585)
        assert!(!should_handle_in_list_view(
            KEY_J,
            true,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Ctrl + Alpha with a Ctrl binding (Ctrl+K = registered copy) is intercepted
        assert!(should_handle_in_list_view(
            KEY_K,
            true,
            false,
            false,
            true,
            false,
            Scope::List,
        ));

        // Search mode
        assert!(should_handle_in_list_view(
            KEY_F,
            false,
            false,
            false,
            true,
            true,
            Scope::List,
        ));

        // Normal alpha input (not command, not search mode)
        assert!(!should_handle_in_list_view(
            KEY_F,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_end() {
        // End gave up its default binding (toggling the marks of the previous pattern) in #1525,
        // so it is not intercepted. It passes through to the default of ItemListView / the tree
        // (move to the end). `Home` is still intercepted because the binding of
        // `select-all-toggle` remains, so the start / end are asymmetric.
        assert!(!should_handle_in_list_view(
            VK_END.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_tree_view(
            VK_END.0, false, false, false, false, false
        ));
        assert!(should_handle_in_list_view(
            VK_HOME.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
    }

    /// A lone `Insert` / `F4` passes through (#1576).
    ///
    /// When #878 moved to the derivation from the binding table, only these 2 keys were left with a
    /// hard-coded listing as a "suppress-only reservation". There is no processing at the
    /// forwarding destination (dispatch), so intercepting them merely produced a **dead key that
    /// produces not even the control default**.
    ///
    /// For `F4`, `Shift+F4` (open a terminal here) was added in #1494, so **only the `Shift` tier
    /// is intercepted**. The mutation in which this returns to true even for a plain press = the
    /// state where the `Shift` lane is mixed back into
    /// [`super::super::binding::intercept_in_view`] loses the pass-through of #1576.
    #[test]
    fn test_should_handle_in_list_view_insert_and_f4_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT};
        for vkey in [VK_INSERT.0, VK_F4.0] {
            assert!(
                !should_handle_in_list_view(vkey, false, false, false, false, false, Scope::List),
                "a lone {vkey:#x} should pass through to the list's default"
            );
            assert!(
                !should_handle_in_tree_view(vkey, false, false, false, false, false),
                "a lone {vkey:#x} should pass through to the tree's default"
            );
        }
        // `Shift+Insert` stays unbound, so it passes through. Only `Shift+F4` is intercepted
        // (#1494).
        assert!(!should_handle_in_list_view(
            VK_INSERT.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(
            should_handle_in_list_view(VK_F4.0, false, true, false, false, false, Scope::List),
            "Shift+F4 should be intercepted and sent to the terminal command"
        );
        assert!(
            should_handle_in_tree_view(VK_F4.0, false, true, false, false, false),
            "Shift+F4 should be intercepted and sent to the terminal command"
        );
    }

    #[test]
    fn test_should_handle_in_list_view_key_slash() {
        // '/' is intercepted in the list/tree as the start key of the instant filter (#642).
        assert!(should_handle_in_list_view(
            KEY_SLASH,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            KEY_SLASH, false, false, false, false, false
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_s() {
        // 'S' is intercepted in the list/tree as the start key of the search mode (#649).
        assert!(should_handle_in_list_view(
            KEY_S,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
        assert!(should_handle_in_tree_view(
            KEY_S, false, false, false, true, false
        ));
    }

    #[test]
    fn test_should_handle_in_list_view_key_q() {
        // Q is always processed as a command even without modifiers
        assert!(should_handle_in_list_view(
            KEY_Q,
            false,
            false,
            false,
            true,
            false,
            Scope::List,
        ));
        // The same during the search mode
        assert!(should_handle_in_list_view(
            KEY_Q,
            false,
            false,
            false,
            true,
            true,
            Scope::List,
        ));
    }

    /// A key with a `Shift` binding is intercepted **only while `Shift` is held** (#1494).
    ///
    /// In the default table, the only key that has a `Shift`-only binding while **its plain press
    /// is free** is `F4` (open a terminal here), so it is taken as the representative. If the
    /// `shift_pressed` gate is removed, a plain press of `F4` loses the pass-through restored in
    /// #1576 — the assert in the lower part catches that mutation.
    ///
    /// A key that also has a binding on the plain-press side (`Shift+C` / `C`, etc.) is picked up
    /// by the lane without modifiers, so this separation does not change the behavior. Conversely,
    /// if the lane without modifiers were narrowed to when `Shift` is not held, `Shift+K` (a
    /// keystroke that falls back to `K` through the modifier fallback) would be cut off before the
    /// intercept — the last assert catches that mutation.
    #[test]
    fn test_should_handle_in_list_view_shift_only_bindings() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        assert!(should_handle_in_list_view(
            VK_F4.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view(
            VK_F4.0,
            false,
            false,
            false,
            false,
            false,
            Scope::List,
        ));
        // A free key without a Shift binding is not intercepted even if Shift is held.
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        assert!(!should_handle_in_list_view(
            VK_F7.0,
            false,
            true,
            false,
            false,
            false,
            Scope::List,
        ));
        // A binding without modifiers is looked up even while Shift is held (the modifier
        // fallback `Shift+K` -> `K`).
        assert!(should_handle_in_list_view(
            KEY_K,
            false,
            true,
            false,
            true,
            false,
            Scope::List,
        ));
    }

    /// The intercept of the incremental search follows the effective start modifier (#1380).
    ///
    /// The global [`super::binding::isearch_keys`] is a single value per process, and swapping it
    /// from a test would leak into other tests running in parallel, so this directly calls
    /// [`should_handle_in_list_view_with`], to which the effective value can be passed
    /// explicitly.
    #[test]
    fn isearch_intercept_follows_keys() {
        use super::super::binding::{Chord, IncrementalSearchKeys, Modifiers};

        let alt_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        // With the Alt setting, Ctrl+J (an unbound letter) is no longer a start key, so it is not
        // intercepted.
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false,
            },
            true,
            false,
            alt_keys,
            Scope::List,
        ));
        // Alt+F is a start key in this setting, so it is intercepted.
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: false,
                alt: true,
            },
            true,
            false,
            alt_keys,
            Scope::List,
        ));

        let shift_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
            }),
            backward: None,
        };
        // With the Shift setting, an unbound Shift+F is intercepted.
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: true,
                alt: false,
            },
            true,
            false,
            shift_keys,
            Scope::List,
        ));

        let none_keys = IncrementalSearchKeys {
            forward: None,
            backward: None,
        };
        // With no assignment, Ctrl+J (an unbound letter) is not intercepted either.
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false,
            },
            true,
            false,
            none_keys,
            Scope::List,
        ));

        // By default (forward=Shift since #2585), Shift+F is intercepted and an unbound Ctrl+J is
        // not (`Ctrl+F` gained a search-mode binding in #2587, so it is intercepted from the
        // binding side).
        let defaults = IncrementalSearchKeys::default();
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: false,
                shift: true,
                alt: false
            },
            true,
            false,
            defaults,
            Scope::List,
        ));
        assert!(!should_handle_in_list_view_with(
            Chord {
                key: KEY_J,
                ctrl: true,
                shift: false,
                alt: false
            },
            true,
            false,
            defaults,
            Scope::List,
        ));

        // In a setting that explicitly specifies `forward = "Ctrl"`, Ctrl+F is intercepted as
        // before.
        let ctrl_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
            }),
            backward: None,
        };
        assert!(should_handle_in_list_view_with(
            Chord {
                key: KEY_F,
                ctrl: true,
                shift: false,
                alt: false
            },
            true,
            false,
            ctrl_keys,
            Scope::List,
        ));
    }

    /// An unassigned `Ctrl`+letter is not intercepted in the list / tree even if the plain letter
    /// has a binding (#2585).
    ///
    /// `Ctrl`+letter does not fall back to the plain letter (`binding::relaxations`), so if the
    /// lane without modifiers were looked up while `Ctrl` is held, nothing would happen at the
    /// forwarding destination and it would merely be swallowed. `Ctrl+S` is the same: the
    /// Omnibar's search-mode start (`S`) does not look at `Ctrl` combinations. As a control, it
    /// also checks that a default binding on the `Ctrl` lane (`Ctrl+K`) is intercepted.
    #[test]
    fn unbound_ctrl_alpha_is_not_intercepted() {
        use super::super::binding::{Chord, IncrementalSearchKeys};
        let ctrl = |key| Chord {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        };
        let plain = |key| Chord {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        };
        let defaults = IncrementalSearchKeys::default();
        for scope in [Scope::List, Scope::Tree] {
            for key in [KEY_R, KEY_N, KEY_S] {
                assert!(
                    !should_handle_in_list_view_with(ctrl(key), true, false, defaults, scope),
                    "Ctrl+{} is being intercepted ({scope:?})",
                    char::from(key as u8)
                );
            }
            assert!(
                should_handle_in_list_view_with(ctrl(KEY_K), true, false, defaults, scope),
                "Ctrl+K (copy to a bookmark) is intercepted on the Ctrl lane ({scope:?})"
            );
        }
        // A plain letter and `S` are intercepted as before.
        assert!(should_handle_in_list_view_with(
            plain(KEY_R),
            true,
            false,
            defaults,
            Scope::List
        ));
        assert!(should_handle_in_list_view_with(
            plain(KEY_S),
            true,
            false,
            defaults,
            Scope::List
        ));
    }
}
