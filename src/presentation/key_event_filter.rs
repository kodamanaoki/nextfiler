// Key event filter
// Filters key events inside the message loop and suppresses
// the default behavior of the ListView (such as its incremental search)

use crate::presentation::components::preview_host::PreviewFocus;
use crate::presentation::keyboard::binding;
use crate::presentation::keyboard::handlers::{
    DefaultKeyboardStateProvider, KeyHandler, KeyboardStateProvider,
    address_bar::AddressBarKeyHandler,
    command_input::CommandInputKeyHandler,
    filter_input::FilterInputKeyHandler,
    global::GlobalKeyHandler,
    list_view::ListViewKeyHandler,
    preview::{PreviewBodyState, PreviewKeyHandler},
    tree_view::TreeViewKeyHandler,
};
use crate::presentation::keyboard::key_mapping;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::{KeyPrefixController, WindowState};
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_MENU, VK_SHIFT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetDlgItem, KF_ALTDOWN, MSG, WM_COMMAND, WM_KEYDOWN, WM_SYSKEYDOWN,
};

/// The interception decision for `WM_SYSKEYDOWN` (outside the pass-through set, the per-vkey Alt
/// lane) (#1037 / #1380).
///
/// In addition to the existing [`binding::intercept_alt_in_view`], it also intercepts with a
/// setting where the launch modifier of the incremental search includes `Alt` (the A–Z-only,
/// exact-modifier-match decision that `isearch_direction` contains). It is the pure-function
/// version that takes the effective launch modifiers `keys` as an argument, and it is separated
/// because [`binding::isearch_keys`] cannot be swapped from a test.
fn intercept_alt_isearch_with(
    vkey: u16,
    ctrl: bool,
    shift: bool,
    alt_down: bool,
    keys: binding::IncrementalSearchKeys,
    scope: binding::Scope,
) -> bool {
    alt_down
        && (binding::intercept_alt_in_view(vkey, scope)
            || keys
                .direction(binding::Chord {
                    key: vkey,
                    ctrl,
                    shift,
                    alt: true,
                })
                .is_some())
}

/// What to do with a keystroke that arrives while waiting for the second stroke of a two-stroke
/// sequence (#1351).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PendingKeyAction {
    /// A modifier key itself (such as the press of `Ctrl` in `Ctrl+K`). Go on to normal handling
    /// while keeping the wait.
    Keep,
    /// Holding down the first stroke (key repeat). Keep the wait and **discard it without passing
    /// it to the later stages**. If it were passed on, the prefix is on an intercept lane, so the
    /// same key would reach dispatch and resolve the wait as the second stroke (if `"X X"`
    /// exists, merely holding the key would run it).
    Swallow,
    /// A keystroke to the list / tree. Send it unconditionally to dispatch and resolve it there as
    /// the second stroke.
    Forward,
    /// A keystroke outside the list / tree. Resolve the wait and then go on to normal handling (so
    /// that a character typed into the address bar does not become the second stroke).
    Cancel,
}

/// Keys that are not counted as the second stroke (#1351). Modifier keys and lock keys, which do
/// nothing by themselves, and the keys involved in IME switching / conversion (`VK_PROCESSKEY` is
/// what the IME substitutes for a keystroke during conversion). This keeps the wait from being
/// resolved by the `Ctrl` press that arrives first when `Ctrl+K` is the second stroke, or by the
/// Hankaku/Zenkaku (half-width/full-width) key while waiting.
fn is_modifier_only_key(vkey: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_CAPITAL, VK_CONVERT, VK_IME_OFF, VK_IME_ON, VK_KANA, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
        VK_LWIN, VK_NONCONVERT, VK_NUMLOCK, VK_OEM_ATTN, VK_OEM_AUTO, VK_OEM_COPY, VK_OEM_ENLW,
        VK_OEM_FINISH, VK_PROCESSKEY, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL,
    };
    [
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
        VK_CAPITAL,
        VK_NUMLOCK,
        VK_SCROLL,
        VK_PROCESSKEY,
        // IME: Kana / Kanji (same value), Convert, Nonconvert, IME on / off.
        VK_KANA,
        VK_CONVERT,
        VK_NONCONVERT,
        VK_IME_ON,
        VK_IME_OFF,
        // On the JIS layout: Eisu (CapsLock), Katakana, Hiragana, Hankaku/Zenkaku (2 values).
        VK_OEM_ATTN,
        VK_OEM_FINISH,
        VK_OEM_COPY,
        VK_OEM_AUTO,
        VK_OEM_ENLW,
    ]
    .iter()
    .any(|k| k.0 == vkey)
}

/// A pure function that decides how to treat a keystroke during the wait (#1351). `in_view` is
/// whether the keystroke target is the list or the tree, `alt_down` is the `Alt` press
/// (`KF_ALTDOWN` of `lParam`), and `repeat` is the key repeat (bit 30 of `lParam` = it was also
/// down just before).
///
/// - **A repeat keeps the wait and is discarded.** A repeat that arrives while waiting is the
///   first stroke held down (the press of the second stroke resolves the wait on its first
///   occurrence, so later repeats arrive outside the wait). If it were counted as the second
///   stroke, holding the key would give "`X X` is not assigned to anything".
/// - **`Alt+F4` / `Alt+Space` resolve the wait and pass to the OS.** Both are reserved keys
///   (close the window / the system menu), which the binding table promises not to take. If they
///   were swallowed as the second stroke, the window could not be closed only while waiting.
fn pending_key_action(in_view: bool, vkey: u16, alt_down: bool, repeat: bool) -> PendingKeyAction {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_SPACE};
    if is_modifier_only_key(vkey) {
        PendingKeyAction::Keep
    } else if repeat {
        PendingKeyAction::Swallow
    } else if alt_down && (vkey == VK_F4.0 || vkey == VK_SPACE.0) {
        PendingKeyAction::Cancel
    } else if in_view {
        PendingKeyAction::Forward
    } else {
        PendingKeyAction::Cancel
    }
}

/// The kind of the control that has the focus
enum ActiveControl {
    ListView,
    TreeView,
    AddressBar,
    FilterInput,
    CommandInput,
    /// The body of the preview pane (the host itself or the EDIT of the body). #1362
    Preview,
    /// The input field of the find bar of the preview pane. #1362
    PreviewFind,
    Unknown,
}

/// The struct that filters key events inside the message loop
pub struct KeyEventFilter {
    main_hwnd: HWND,
    provider: Box<dyn KeyboardStateProvider>,
    global_handler: GlobalKeyHandler,
    list_view_handler: ListViewKeyHandler,
    tree_view_handler: TreeViewKeyHandler,
    address_bar_handler: AddressBarKeyHandler,
    filter_input_handler: FilterInputKeyHandler,
    command_input_handler: CommandInputKeyHandler,
    preview_handler: PreviewKeyHandler,
}

impl KeyEventFilter {
    /// Creates a new KeyEventFilter
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            provider: Box::new(DefaultKeyboardStateProvider),
            global_handler: GlobalKeyHandler::new(main_hwnd),
            list_view_handler: ListViewKeyHandler::new(main_hwnd),
            tree_view_handler: TreeViewKeyHandler::new(main_hwnd),
            address_bar_handler: AddressBarKeyHandler::new(main_hwnd),
            filter_input_handler: FilterInputKeyHandler::new(main_hwnd),
            command_input_handler: CommandInputKeyHandler::new(main_hwnd),
            preview_handler: PreviewKeyHandler::new(main_hwnd),
        }
    }

    /// Creates one with a specified provider, for tests
    pub fn new_with_provider(main_hwnd: HWND, provider: Box<dyn KeyboardStateProvider>) -> Self {
        Self {
            main_hwnd,
            provider,
            global_handler: GlobalKeyHandler::new(main_hwnd),
            list_view_handler: ListViewKeyHandler::new(main_hwnd),
            tree_view_handler: TreeViewKeyHandler::new(main_hwnd),
            address_bar_handler: AddressBarKeyHandler::new(main_hwnd),
            filter_input_handler: FilterInputKeyHandler::new(main_hwnd),
            command_input_handler: CommandInputKeyHandler::new(main_hwnd),
            preview_handler: PreviewKeyHandler::new(main_hwnd),
        }
    }

    /// Determines the kind of the active control from the focus state
    ///
    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 APIs (GetDlgItem).
    unsafe fn determine_active_control(
        &self,
        state: &WindowState,
        focus_hwnd: HWND,
        message: &MSG,
    ) -> ActiveControl {
        use crate::presentation::constants::id;
        let address_bar_hwnd = unsafe {
            GetDlgItem(Some(self.main_hwnd), id::ADDRESS_BAR).unwrap_or(HWND(null_mut()))
        };
        let tree_hwnd =
            unsafe { GetDlgItem(Some(self.main_hwnd), id::TREE_VIEW).unwrap_or(HWND(null_mut())) };
        let focus_parent = self.provider.get_parent(focus_hwnd);

        // ListView check: confirm whether the list view of an active pane is the sender of the
        // message
        let is_list_view = state
            .ui
            .pane_manager
            .panes
            .iter()
            .filter_map(|pane| pane.active_tab().list_view.as_ref())
            .any(|lv| lv.get_handle() == message.hwnd);
        if is_list_view {
            return ActiveControl::ListView;
        }

        // TreeView check
        if (message.hwnd == tree_hwnd || focus_hwnd == tree_hwnd)
            && state.ui.layout_state.show_tree_view
        {
            return ActiveControl::TreeView;
        }

        // The preview pane (#1362). The body and the input field of the search are split into
        // separate lanes — if they were merged, `/` and letters could not be typed into a search
        // word. The hit test is held by the host itself (`focus_kind`).
        if let Some(host) = state.ui.ui_components.preview_host.as_ref() {
            match host.focus_kind(focus_hwnd) {
                Some(PreviewFocus::Body) => return ActiveControl::Preview,
                Some(PreviewFocus::Find) => return ActiveControl::PreviewFind,
                None => {}
            }
        }

        // Omnibar (the single COMBOBOX of the address bar row, #644) check. When the focus is on
        // the Omnibar, dispatch the handler by mode: filter mode is FilterInput (intercepts
        // Esc/Enter), everything else is AddressBar for path editing.
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            if focus_hwnd == ab_hwnd
                || message.hwnd == ab_hwnd
                || focus_hwnd == address_bar_hwnd
                || focus_parent == address_bar_hwnd
                || self.provider.is_child(ab_hwnd, focus_hwnd)
                || self.provider.is_child(address_bar_hwnd, focus_hwnd)
            {
                use crate::presentation::components::omnibar::OmnibarMode;
                match state.ui.ui_components.omnibar_mode {
                    // The key handling of search mode (#649) is the same as the filter's
                    // (intercept Esc/Enter for application-side handling, swallow F4/↑/↓ to
                    // prevent history walking), so it is shared. Mark mode (#860) is the same
                    // (Enter confirms, Esc clears). Tree filtering (#1447) is the same too (Enter
                    // focuses the tree, Esc clears).
                    OmnibarMode::Filter
                    | OmnibarMode::TreeFilter
                    | OmnibarMode::Search
                    | OmnibarMode::Mark => {
                        return ActiveControl::FilterInput;
                    }
                    // The tab list (#1392) and "Go to place" (#1425) have the same container and
                    // the same keystrokes (↑/↓ select a candidate, only Enter/Esc are
                    // intercepted).
                    OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => {
                        return ActiveControl::CommandInput;
                    }
                    // In breadcrumb mode the COMBOBOX is hidden and holds no focus, but should the
                    // focus remain, treating it as path editing does no harm (#676).
                    OmnibarMode::Edit | OmnibarMode::Breadcrumb => {
                        return ActiveControl::AddressBar;
                    }
                }
            }
        }

        ActiveControl::Unknown
    }

    /// If a focus-independent command (#906) can be looked up, sends it to main and returns
    /// `true`.
    ///
    /// The [`GlobalKeyHandler`] does the same, but that one is **after the routes that cut off
    /// with a dedicated handler (the inline rename / the find bar of the preview)**. It is split
    /// out here for when the cutting-off side decides "I want it through anyway".
    ///
    /// The allowlist is narrowed to function keys by [`binding::focus_independent_command_for`],
    /// so even calling it in an input field does not steal the keystrokes of a word.
    ///
    /// [`GlobalKeyHandler`]: crate::presentation::keyboard::handlers::global::GlobalKeyHandler
    fn take_focus_independent(&self, state: &WindowState, vkey: u16) -> bool {
        let chord = binding::Chord {
            key: vkey,
            ctrl: self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
            shift: self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
            alt: self.provider.get_key_state(VK_MENU.0 as i32) < 0,
        };
        // Look up by the assignment of the pane to return to (#1351. The same as
        // `GlobalKeyHandler`).
        let scope = state.ui.layout_state.last_focused_pane.binding_scope();
        match binding::focus_independent_command_for(chord, scope) {
            Some(id) => {
                self.provider
                    .send_message(self.main_hwnd, WM_COMMAND, WPARAM(id), LPARAM(0));
                true
            }
            None => false,
        }
    }

    /// Whether the focus is in the EDIT of the inline rename (#899 list / #1050 tree).
    ///
    /// The EDIT is overlaid as a child of the view, and the list view and the tree view have a
    /// child window only during this editing. Therefore "the parent of the focus is one of the
    /// views" can be judged as being in editing.
    fn is_inline_rename_edit(&self, state: &WindowState, focus_hwnd: HWND) -> bool {
        let parent = self.provider.get_parent(focus_hwnd);
        if parent.is_invalid() {
            return false;
        }
        if state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.get_handle() == parent)
        {
            return true;
        }
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .filter_map(|pane| pane.active_tab().list_view.as_ref())
            .any(|lv| lv.get_handle() == parent)
    }

    /// Whether `focus` is inside the floating preview (#1443) of this main window.
    fn in_floating_preview(
        provider: &dyn KeyboardStateProvider,
        state: &WindowState,
        focus: HWND,
    ) -> bool {
        state
            .ui
            .ui_components
            .preview_window
            .as_ref()
            .is_some_and(|w| focus == w.hwnd() || provider.is_child(w.hwnd(), focus))
    }

    /// Handles a WM_KEYDOWN message
    /// Return value: true = the message is consumed (continue), false = normal handling (Dispatch)
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
    pub unsafe fn process_keydown(&self, message: &MSG) -> bool {
        // Keys combined with Alt arrive as WM_SYSKEYDOWN. Normal key handling deals only with
        // WM_KEYDOWN, but only the keys that open the history dropdown on the Omnibar in filter
        // mode (Alt+↓ / Alt+↑) are consumed here, so that the COMBOBOX does not open the dropdown
        // (#644). Alt+F4 is the standard Windows shortcut for closing the window, so it is not
        // suppressed (it is left to the default handling).
        let is_syskey = message.message == WM_SYSKEYDOWN;
        if message.message != WM_KEYDOWN && !is_syskey {
            return false;
        }

        let vkey = message.wParam.0 as u16;

        // Check the focus state
        let focus_hwnd = self.provider.get_focus();

        // Get the state from WindowState
        let state_ptr = self
            .provider
            .get_window_long_ptr(self.main_hwnd, GWLP_USERDATA.0)
            as *mut WindowState;

        if state_ptr.is_null() {
            return false;
        }
        let state = unsafe { &*state_ptr };

        // When the focus is on anything other than the main window or its child windows, regard it
        // as input to another dialog or control and skip the filter handling. The inside of the
        // floating preview (#1443) is an exception — the separate window is not a child of the main
        // window, but the host inside is the preview of this main window itself.
        if focus_hwnd != self.main_hwnd
            && !self.provider.is_child(self.main_hwnd, focus_hwnd)
            && !Self::in_floating_preview(self.provider.as_ref(), state, focus_hwnd)
        {
            return false;
        }

        // The second stroke of a two-stroke sequence (#1351). It is picked up **before any of the
        // global tier, the pass-through set, the intercept lanes and the `WM_SYSKEYDOWN` branch**
        // — the second stroke can be anything regardless of the single strokes of the binding table
        // (`Tab`, `1` to `3`, arrows, `Enter`, `Alt`+letter, an unbound letter), so leaving it to
        // any later stage would have it stolen or passed through. If it is consumed here it does
        // not go through `TranslateMessage`, so no `WM_CHAR` / `WM_SYSCHAR` is generated either
        // (the second stroke of `Alt`+letter does not flow into the mnemonic matching of the menu
        // bar).
        //
        // A keystroke outside the list / tree (the address bar, the preview, the EDIT of the
        // inline rename) resolves the wait and then flows through as usual. The release on gaining
        // focus is set up only for the list / tree / Home, so the release when the user moved to
        // the address bar by a click is this code's job.
        if KeyPrefixController::is_pending(state) {
            let active = unsafe { self.determine_active_control(state, focus_hwnd, message) };
            let in_view = matches!(active, ActiveControl::ListView | ActiveControl::TreeView);
            let lparam = message.lParam.0 as u32;
            let alt_down = lparam & (KF_ALTDOWN << 16) != 0;
            let repeat = lparam & (1 << 30) != 0;
            match pending_key_action(in_view, vkey, alt_down, repeat) {
                PendingKeyAction::Keep => {}
                PendingKeyAction::Swallow => return true,
                PendingKeyAction::Forward => {
                    send_key_event_via(self.provider.as_ref(), self.main_hwnd, vkey);
                    return true;
                }
                PendingKeyAction::Cancel => KeyPrefixController::cancel(state),
            }
        }

        // WM_SYSKEYDOWN (keys combined with Alt, and F10 alone / with Shift): consumes only the
        // suppression of the Omnibar's dropdown launch keys, the rectangular selection of the
        // preview body (Alt+Shift+arrow, #2050), and chords that can be looked up from the binding
        // table (history navigation Alt+←/→, #1037 and others). Everything else (the Alt menu,
        // the normal window handling of Alt+F4, and so on) is left to the default.
        if is_syskey {
            let active = unsafe { self.determine_active_control(state, focus_hwnd, message) };

            // Suppress only Alt+↓ / Alt+↑. Alt+F4 (the standard shortcut for closing the window) is
            // not included.
            let is_dropdown_key = vkey == VK_DOWN.0 || vkey == VK_UP.0;
            if is_dropdown_key && matches!(active, ActiveControl::FilterInput) {
                return true;
            }

            // WM_SYSKEYDOWN arrives not only with Alt but also for **F10 alone**, so confirm the
            // Alt press with KF_ALTDOWN (bit 29) of lParam.
            let alt_down = (message.lParam.0 as u32) & (KF_ALTDOWN << 16) != 0;

            // The preview body (#2050): `Alt+Shift+arrow/Home/End` creates and extends the
            // rectangular selection. The binding table is not consulted (it is a different thing
            // from the Alt lane of the list / tree, and the assignments of `[keybindings]` never
            // flow here). A key that was not consumed passes through to the default handling of the
            // EDIT (the EDIT does nothing for `Alt+←` and the like).
            if matches!(active, ActiveControl::Preview) {
                let Some(host) = state.ui.ui_components.preview_host.as_ref() else {
                    return false;
                };
                if !alt_down {
                    return false;
                }
                return self.preview_handler.handle_body_syskey(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    host.hwnd(),
                    host.body_key_state(),
                    self.provider.as_ref(),
                );
            }

            // Interception is done only when the list / tree has focus (not on the Omnibar while
            // text is being typed, and so on). Dispatch at the forwarding destination resolves per
            // scope with the chord including alt.
            let Some(scope) = (match active {
                ActiveControl::ListView => Some(binding::Scope::List),
                ActiveControl::TreeView => Some(binding::Scope::Tree),
                _ => None,
            }) else {
                return false;
            };

            // Keys of the pass-through set (arrows / PageUp / PageDown / F10) are decided on the
            // exact-match lane whether or not Alt is pressed (#1575). If they were handed to the
            // per-vkey Alt lane, the promise "exactly the chord written, only on the side that has
            // focus" would break only in the Alt tier — even assigning only `Alt+PageUp` would make
            // `Shift+Alt+PageUp` the same command through the modifier fallback, and an assignment
            // specific to List would swallow even `Alt+←` on the tree side.
            //
            // If unassigned, it is left to the default handling as before (F10 = start the menu
            // bar, Shift+F10 = the WM_CONTEXTMENU that DefWindowProc generates, Alt+↑/↓ = nothing).
            // Before #1575, the non-Alt side of this band was on no lane, and it was in the state
            // "assigning it does nothing and not even a warning is shown".
            let intercepted = if key_mapping::is_pass_through_key(vkey) {
                key_mapping::intercept_pass_through_key(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    alt_down,
                    scope,
                )
            } else {
                // Outside the pass-through set it is the per-vkey Alt lane as before. Unless the
                // Alt press is confirmed, assigning `Alt+F10` in the settings (#41) would consume
                // even a plain F10. This lane also serves as the interception for a setting where
                // the launch modifier of the incremental search includes Alt (#1380) —
                // `intercept_alt_isearch_with` contains it.
                intercept_alt_isearch_with(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    alt_down,
                    binding::isearch_keys(),
                    scope,
                )
            };
            if intercepted {
                // It is fine to consume it here. There is a concern that without passing it to
                // DefWindowProc the menu bar would open on releasing Alt, but checking on a real
                // machine showed it does not (Windows tracks whether the menu needs activating on
                // the input queue side, and it is canceled by the keystroke of another key itself).
                // It does not go through TranslateMessage either, so the warning beep from
                // WM_SYSCHAR for an unsupported mnemonic does not sound.
                send_key_event_via(self.provider.as_ref(), self.main_hwnd, vkey);
                return true;
            }
            return false;
        }

        // During the inline rename (#899), nothing is intercepted at all. The overlaid EDIT is a
        // child window of the list view, and `determine_active_control` hits none of them and
        // passes through, but the global handler in front of it would steal `Tab` and the
        // focus-independent commands (`F1` and others). During editing, cut off here and hand
        // everything to the default handling of the EDIT.
        // **This does not let the focus-independent commands (#906) through either.** If the
        // allowlist were evaluated before the early return, `F1` would open even during editing,
        // but the moment the focus moves because of creating the modal, the EDIT receives
        // `WM_KILLFOCUS` (`wparam` = dialog ≠ NULL) and enters the **confirm route** of
        // `inline_edit` (measured: the EDIT of the list is destroyed. If a name had been typed,
        // **that rename is confirmed**). A rename running just because the user tried to look at
        // the help is worse than F1 not working.
        // One could get by with the same "park" as on deactivation, but the return destination
        // after closing the dialog is the main window, so it is not covered by `refocus_if_parked`
        // (which starts from the `WM_SETFOCUS` of the list).
        if self.is_inline_rename_edit(state, focus_hwnd) {
            return false;
        }

        // The find bar of the preview (#1362) is also **a place to type text**, so cut off before
        // the global tier. If it were let through, `Tab` and the focus-independent commands (`F1`
        // and others) would be taken first and never reach the input field (the same reason the
        // EDIT of the inline rename is protected by an early return).
        if let Some(host) = state.ui.ui_components.preview_host.as_ref()
            && host.focus_kind(focus_hwnd) == Some(PreviewFocus::Find)
        {
            // **But the focus-independent commands (#906) are looked up first.** If this were
            // skipped, `F1` (help) and `F3` (open and close the preview) would die only while the
            // user is in the find bar — `F3` in particular would become a one-way state where "you
            // cannot close the pane you are in" (measured).
            //
            // This is the opposite judgment from the early return of the inline rename, which skips
            // the allowlist **on purpose**, and the grounds is that the allowlist is **limited to
            // function keys** (`focus_independent_command_for`). They are keys that do not produce
            // characters, so not a single keystroke of a word is stolen.
            if self.take_focus_independent(state, vkey) {
                return true;
            }
            let shift = self.provider.get_key_state(VK_SHIFT.0 as i32) < 0;
            return self.preview_handler.handle_find(
                vkey,
                shift,
                host.hwnd(),
                self.provider.as_ref(),
            );
        }

        // Check the state of the Ctrl key
        let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;

        // 1. Handle the global shortcuts first
        if self
            .global_handler
            .handle(vkey, ctrl_pressed, state, message, self.provider.as_ref())
        {
            return true;
        }

        // 2. Determine the active control and delegate to the individual handler
        match unsafe { self.determine_active_control(state, focus_hwnd, message) } {
            ActiveControl::ListView => self.list_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::TreeView => self.tree_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::AddressBar => self.address_bar_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::FilterInput => self.filter_input_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::CommandInput => self.command_input_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            // The preview body (#1362). It consumes only opening and closing the search, and hands
            // selection, copying and scrolling to the default handling of the EDIT of the body.
            ActiveControl::Preview => match state.ui.ui_components.preview_host.as_ref() {
                Some(host) => self.preview_handler.handle_body(
                    vkey,
                    ctrl_pressed,
                    host.hwnd(),
                    // The host does not know the container (right dock or separate window, #1443),
                    // so fill it in here.
                    PreviewBodyState {
                        floating_window: state
                            .ui
                            .ui_components
                            .preview_window
                            .as_ref()
                            .map(|w| w.hwnd()),
                        ..host.body_key_state()
                    },
                    self.provider.as_ref(),
                ),
                None => false,
            },
            // The input field of the search is cut off before the global tier below, so it never
            // comes here. It is connected to the same handling for exhaustiveness (the behavior
            // does not change even if it were reached).
            ActiveControl::PreviewFind => match state.ui.ui_components.preview_host.as_ref() {
                Some(host) => {
                    let shift = self.provider.get_key_state(VK_SHIFT.0 as i32) < 0;
                    self.preview_handler.handle_find(
                        vkey,
                        shift,
                        host.hwnd(),
                        self.provider.as_ref(),
                    )
                }
                None => false,
            },
            ActiveControl::Unknown => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // #895: the provider mock and the WindowState creation use the shared helpers of the keyboard
    // layer (this file used to keep private ones of the same shape).
    use crate::presentation::keyboard::handlers::test_support::{
        RecordingProvider, Sent, key_msg, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_F, VK_TAB};
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, MSG, WM_SYSKEYDOWN};

    #[test]
    fn test_navigation_keys_pass_through() {
        let main_hwnd = test_hwnd(1);
        let list_view_hwnd = test_hwnd(2);

        let provider = RecordingProvider::new();
        provider.set_focus(list_view_hwnd);
        provider.set_parent(list_view_hwnd, main_hwnd);

        // Set the WindowState
        let state = Box::new(create_test_state());
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let result = unsafe { filter.process_keydown(&key_msg(list_view_hwnd, VK_DOWN.0)) };
        assert!(!result);
    }

    /// When the input field of the Omnibar has focus, the mode decides where keys are dispatched.
    /// Filtering, search and mark of the list / tree go to `FilterInput` (intercepts Esc/Enter and
    /// swallows the history keys), the command palette and the tab list go to `CommandInput`, and
    /// path editing and the breadcrumb go to `AddressBar`.
    ///
    /// Fails when: TreeFilter is dispatched to something other than `FilterInput` (`Esc` / `Enter`
    /// do not reach the application, so the user cannot leave the tree filtering, and the history
    /// dropdown opens).
    #[test]
    fn omnibar_mode_decides_which_handler_owns_the_input_box() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::tests::mocks::MockAddressBar;

        let main_hwnd = test_hwnd(1);
        let ab_hwnd = test_hwnd(4);
        let provider = RecordingProvider::new();
        provider.set_focus(ab_hwnd);
        provider.set_parent(ab_hwnd, main_hwnd);
        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let cases = [
            (OmnibarMode::Filter, "FilterInput"),
            (OmnibarMode::TreeFilter, "FilterInput"),
            (OmnibarMode::Search, "FilterInput"),
            (OmnibarMode::Mark, "FilterInput"),
            (OmnibarMode::Command, "CommandInput"),
            (OmnibarMode::Tabs, "CommandInput"),
            (OmnibarMode::Go, "CommandInput"),
            (OmnibarMode::Edit, "AddressBar"),
            (OmnibarMode::Breadcrumb, "AddressBar"),
        ];
        for (mode, expected) in cases {
            let mut state = create_test_state();
            let mut ab = MockAddressBar::new();
            ab.handle = ab_hwnd;
            state.ui.ui_components.address_bar = Some(Box::new(ab));
            state.ui.ui_components.omnibar_mode = mode;

            let active = unsafe {
                filter.determine_active_control(&state, ab_hwnd, &key_msg(ab_hwnd, VK_TAB.0))
            };
            let actual = match active {
                ActiveControl::FilterInput => "FilterInput",
                ActiveControl::CommandInput => "CommandInput",
                ActiveControl::AddressBar => "AddressBar",
                _ => "other",
            };
            assert_eq!(actual, expected, "{mode:?}");
        }
    }

    #[test]
    fn test_global_shortcuts() {
        let main_hwnd = test_hwnd(1);
        let provider = RecordingProvider::new();
        provider.set_focus(main_hwnd);

        let state = Box::new(create_test_state());
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let result = unsafe { filter.process_keydown(&key_msg(main_hwnd, VK_TAB.0)) };
        assert!(result); // Tab should be consumed by GlobalKeyHandler

        // #685: KEY_EVENT is sent by WM_APP_DISPATCH, and vkey rides in the Box<AppMessage> of
        // LPARAM.
        assert_eq!(provider.take_sent(), vec![Sent::KeyEvent(VK_TAB.0)]);
    }

    #[test]
    fn test_list_view_shortcut() {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        provider.set_focus(lv_hwnd);
        provider.set_parent(lv_hwnd, main_hwnd);

        let mut state = create_test_state();
        // Set the handle of the list view so that the decision logic goes through
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        // Shift + F (Search, #2585) in ListView
        provider.set_key_state(VK_SHIFT.0 as i32, -1);

        let result = unsafe { filter.process_keydown(&key_msg(lv_hwnd, VK_F.0)) };
        assert!(result); // Shift+F should be consumed

        assert_eq!(provider.take_sent(), vec![Sent::KeyEvent(VK_F.0)]);
    }

    /// During the inline rename (#899), nothing is intercepted at all, global shortcuts included.
    ///
    /// The overlaid EDIT is a child of the list view, so unless it passes through, a command runs
    /// just from typing `F5` (refresh to the latest information) or `Tab`. The same table also
    /// pins that when not editing (the focus is on the list view itself) keys are intercepted as
    /// before.
    #[test]
    fn inline_rename_edit_passes_every_key_through() {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let edit_hwnd = test_hwnd(3);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        let state_box = Box::new(state);

        // (focus target, expected consumption, description)
        let cases: &[(HWND, bool, &str)] = &[
            (edit_hwnd, false, "F5 passes on an EDIT being edited"),
            (lv_hwnd, true, "when not editing, it refreshes as before"),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, lv_hwnd);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe {
                filter.process_keydown(&key_msg(
                    *focus,
                    windows::Win32::UI::Input::KeyboardAndMouse::VK_F5.0,
                ))
            };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// During the inline rename of the tree (#1050), nothing is intercepted at all either.
    ///
    /// The EDIT is overlaid as a child of the tree view. If only the list view were looked at, `F1`
    /// (a focus-independent command) typed while a name is being entered in the tree would open
    /// the help.
    #[test]
    fn tree_inline_rename_edit_passes_every_key_through() {
        use crate::tests::mocks::MockTreeView;

        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(4);
        let edit_hwnd = test_hwnd(5);

        let mut state = create_test_state();
        let mut mock_tv = MockTreeView::new(Vec::new());
        mock_tv.handle = tree_hwnd;
        state.ui.tree_view_state.view = Some(Box::new(mock_tv));
        let state_box = Box::new(state);

        // (focus target, expected consumption, description)
        let cases: &[(HWND, bool, &str)] = &[
            (
                edit_hwnd,
                false,
                "F1 is not intercepted on the EDIT being edited in the tree",
            ),
            (tree_hwnd, true, "when not editing, it opens help as before"),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(tree_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, tree_hwnd);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe {
                filter.process_keydown(&key_msg(
                    *focus,
                    windows::Win32::UI::Input::KeyboardAndMouse::VK_F1.0,
                ))
            };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// During the inline rename, **`F1` (a focus-independent command, #906) also** passes through.
    ///
    /// `binding::FOCUS_INDEPENDENT_COMMANDS` exists so that commands "work even while typing in the
    /// address bar or the Omnibar", but the EDIT of the edit in place is deliberately excluded. The
    /// moment the focus moves because of creating the modal, the EDIT receives `WM_KILLFOCUS`
    /// (`wparam` ≠ NULL) and enters the confirm route of `inline_edit` = **the rename is confirmed
    /// with the half-typed name** (measured). If this loosens, a file's name changes just from
    /// trying to look at the help. The same table also pins that when not editing it opens as
    /// before.
    #[test]
    fn inline_rename_edit_also_swallows_the_help_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F1;

        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let edit_hwnd = test_hwnd(3);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        let state_box = Box::new(state);

        // (focus target, expected consumption, description)
        let cases: &[(HWND, bool, &str)] = &[
            (edit_hwnd, false, "F1 also passes on an EDIT being edited"),
            (lv_hwnd, true, "when not editing, the list opens as before"),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, lv_hwnd);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe { filter.process_keydown(&key_msg(*focus, VK_F1.0)) };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// A `MSG` for `WM_SYSKEYDOWN`. Sets the Alt press (`KF_ALTDOWN`) in `lParam`.
    fn syskey_msg(hwnd: HWND, vkey: u16) -> MSG {
        MSG {
            message: WM_SYSKEYDOWN,
            lParam: LPARAM((KF_ALTDOWN << 16) as isize),
            ..key_msg(hwnd, vkey)
        }
    }

    /// A `WM_SYSKEYDOWN` without Alt (a plain `F10` arrives in this form).
    fn syskey_msg_without_alt(hwnd: HWND, vkey: u16) -> MSG {
        MSG {
            message: WM_SYSKEYDOWN,
            ..key_msg(hwnd, vkey)
        }
    }

    /// Passes a `MSG` through with the list focused, and returns `(whether it was consumed, the
    /// send record)` (#1037).
    fn press_in_list(msg_of: fn(HWND, u16) -> MSG, vkey: u16) -> (bool, Vec<Sent>) {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        provider.set_focus(lv_hwnd);
        provider.set_parent(lv_hwnd, main_hwnd);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
        let consumed = unsafe { filter.process_keydown(&msg_of(lv_hwnd, vkey)) };
        (consumed, provider.take_sent())
    }

    /// History navigation (#1037): `Alt+←` / `Alt+→` are intercepted when the list has focus and
    /// forwarded to the main window (the resolution chord → Command ID is done by dispatch at the
    /// forwarding destination).
    #[test]
    fn alt_arrows_are_forwarded_from_the_list_view() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(syskey_msg, vkey);
            assert!(consumed, "Alt+{vkey:#x} should be consumed");
            assert_eq!(sent, vec![Sent::KeyEvent(vkey)]);
        }
    }

    /// `←` / `→` without `Alt` pass through to the list default (column movement) as before
    /// (#1037).
    #[test]
    fn plain_arrows_still_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(key_msg, vkey);
            assert!(!consumed, "unmodified {vkey:#x} should pass through");
            assert!(sent.is_empty());
        }
    }

    /// A `WM_SYSKEYDOWN` without Alt is not intercepted even for a key that has an Alt binding
    /// (#1037). A plain `F10` arrives in this form, so deciding by vkey alone without looking at
    /// `KF_ALTDOWN` of `lParam` would make even the default behavior of a plain `F10` disappear
    /// when `Alt+F10` is assigned in the settings (#41).
    #[test]
    fn syskeydown_without_alt_context_is_not_intercepted() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(syskey_msg_without_alt, vkey);
            assert!(
                !consumed,
                "{vkey:#x} without Alt pressed should be left to the default handling"
            );
            assert!(sent.is_empty());
        }
    }

    /// A plain / `Shift`-combined `F10` is left to the default handling **as long as it has no
    /// assignment** (#1575).
    ///
    /// Windows treats `F10` as the key that starts the menu bar, so it arrives as `WM_SYSKEYDOWN`
    /// even when `Alt` is not pressed (the same for `Shift+F10`; measured). #1575 also passed this
    /// band through the exact-match lane, so it now "works once assigned", but the premise is that
    /// **while unassigned, the menu bar start and the context menu of `Shift+F10` are not impaired
    /// by even a millimeter**. This fails when the condition of the lane is loosened (it consumes
    /// even though unbound, and only the default behavior of F10 disappears).
    ///
    /// The reverse direction (consumed once assigned) cannot be checked in a unit test because the
    /// effective table is one for the whole process. The nature of the lane itself is checked on
    /// the `binding::merge` side, and the connectivity of the route by in-app verification.
    #[test]
    fn f10_is_left_to_the_menu_bar_while_unbound() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F10, VK_SHIFT};
        for shift in [false, true] {
            let main_hwnd = test_hwnd(1);
            let lv_hwnd = test_hwnd(2);
            let provider = RecordingProvider::new();
            provider.set_focus(lv_hwnd);
            provider.set_parent(lv_hwnd, main_hwnd);
            if shift {
                provider.set_key_state(VK_SHIFT.0 as i32, -1);
            }
            let mut state = create_test_state();
            let mut mock_lv = MockListView::new();
            mock_lv.handle = lv_hwnd;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );

            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed =
                unsafe { filter.process_keydown(&syskey_msg_without_alt(lv_hwnd, VK_F10.0)) };
            assert!(
                !consumed,
                "an unassigned F10 (shift={shift}) should be left to the default handling"
            );
            assert!(provider.take_sent().is_empty());
        }
    }

    /// `Shift+Alt+←` is not intercepted (#1575. A review finding of PR#1602).
    ///
    /// The default table has only `Alt+←`. Keys of the pass-through set are decided **exact-match**
    /// in the `Alt` tier too, so the tier with `Shift` added stays unbound and falls to the default
    /// handling. Before #1575 the per-vkey Alt lane picked it up, and through the modifier
    /// fallback at the forwarding destination it became the same history navigation as `Alt+←` —
    /// the same shape as assigning `Alt+PageUp` dragging in even `Shift+Alt+PageUp`.
    ///
    /// That a plain `Alt+←` keeps working is checked by
    /// `alt_arrows_are_forwarded_from_the_list_view`.
    #[test]
    fn shift_alt_arrow_is_not_intercepted() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_SHIFT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let main_hwnd = test_hwnd(1);
            let lv_hwnd = test_hwnd(2);
            let provider = RecordingProvider::new();
            provider.set_focus(lv_hwnd);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_key_state(VK_SHIFT.0 as i32, -1);
            let mut state = create_test_state();
            let mut mock_lv = MockListView::new();
            mock_lv.handle = lv_hwnd;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );

            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&syskey_msg(lv_hwnd, vkey)) };
            assert!(
                !consumed,
                "Shift+Alt+{vkey:#x} should be left to the default handling"
            );
            assert!(provider.take_sent().is_empty());
        }
    }

    /// A `WM_SYSKEYDOWN` of a key with no Alt binding (a menu bar mnemonic and the like) is not
    /// intercepted.
    #[test]
    fn other_alt_keys_are_left_to_the_default_menu_handling() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_MENU};
        for vkey in [VK_F.0, VK_F4.0, VK_MENU.0] {
            let (consumed, sent) = press_in_list(syskey_msg, vkey);
            assert!(
                !consumed,
                "Alt+{vkey:#x} should be left to the default handling"
            );
            assert!(sent.is_empty());
        }
    }

    /// `intercept_alt_isearch_with` (#1380): intercepts the letters of `WM_SYSKEYDOWN` only with a
    /// setting where the effective launch modifiers include Alt. The global
    /// [`binding::isearch_keys`] cannot be swapped, so the decision helper is called directly.
    #[test]
    fn alt_isearch_letters_are_intercepted_on_syskey() {
        use crate::presentation::keyboard::binding::{IncrementalSearchKeys, Modifiers};
        use crate::presentation::keyboard::constants::{KEY_F, KEY_K};

        let alt_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        assert!(
            intercept_alt_isearch_with(KEY_K, false, false, true, alt_keys, binding::Scope::List),
            "Alt+K (alt_down) with the Alt setting is intercepted"
        );

        let default_keys = IncrementalSearchKeys::default();
        assert!(
            !intercept_alt_isearch_with(
                KEY_F,
                false,
                false,
                true,
                default_keys,
                binding::Scope::List
            ),
            "Alt+F with the default setting (forward=Shift) does not steal the mnemonic"
        );

        let alt_shift_keys = IncrementalSearchKeys {
            forward: None,
            backward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: true,
            }),
        };
        assert!(
            intercept_alt_isearch_with(
                KEY_K,
                false,
                true,
                true,
                alt_shift_keys,
                binding::Scope::List
            ),
            "Alt+Shift+K with the Alt+Shift setting is intercepted"
        );

        assert!(
            !intercept_alt_isearch_with(KEY_K, false, false, false, alt_keys, binding::Scope::List),
            "with alt_down=false (equivalent to a plain F10), even a letter is not intercepted"
        );
    }

    // ─── The find bar of the preview (#1362) ─────────────────────────────────

    /// A state for verification that carries a preview host with a real HWND.
    ///
    /// The input field of the search is a real EDIT, and the hit test (`focus_kind`) works by
    /// matching the HWND, so a mock cannot reproduce the route. Only one is created, with a
    /// message-only window as the parent (the same convention as the tests of
    /// `virtual_data_object`).
    fn state_with_open_find_bar() -> (WindowState, HWND, HWND) {
        use crate::presentation::components::preview_host::{PreviewColors, PreviewContent};
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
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
        .expect("message-only parent window");

        let colors =
            PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
        let mut host =
            crate::presentation::components::preview_host::PreviewHost::create(parent, colors)
                .expect("preview host");
        // The bar opens only while text is shown.
        host.set_content(PreviewContent::Text("foo bar".into()));
        host.open_find_for_test();
        let find_hwnd = host
            .find_input_hwnd_for_test()
            .expect("input field of the search");

        let mut state = create_test_state();
        state.ui.ui_components.preview_host = Some(host);
        (state, parent, find_hwnd)
    }

    /// `F3` (open and close the preview) and `F1` (help) work while in the find bar too (#1362).
    ///
    /// This route **returns early before the global tier**, so unless it looks up the allowlist
    /// (#906) itself, they slip past. On a real machine the pane could no longer be closed (the
    /// item that actually failed in the re-verification of `F3`).
    #[test]
    fn focus_independent_keys_still_work_inside_the_find_bar() {
        use crate::presentation::components::menu::{IDM_HELP_SHORTCUTS, IDM_VIEW_PREVIEW};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F1, VK_F3};

        for (vkey, expected) in [(VK_F3.0, IDM_VIEW_PREVIEW), (VK_F1.0, IDM_HELP_SHORTCUTS)] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, find_hwnd) = state_with_open_find_bar();
            let provider = RecordingProvider::new();
            provider.set_focus(find_hwnd);
            provider.set_parent(find_hwnd, main_hwnd);

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(find_hwnd, vkey)) };

            assert!(
                consumed,
                "vkey={vkey:#x} should be consumed inside the bar too"
            );
            assert_eq!(
                provider.take_sent(),
                vec![Sent::Command(expected)],
                "vkey={vkey:#x}"
            );
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// The state where the EDIT of the body has focus (the bar is closed). `(state, parent, HWND
    /// of the body)`.
    fn state_with_text_body() -> (WindowState, HWND, HWND) {
        let (mut state, parent, _find) = state_with_open_find_bar();
        let host = state.ui.ui_components.preview_host.as_mut().expect("host");
        let body_hwnd = host.body_hwnd_for_test().expect("EDIT of the body");
        (state, parent, body_hwnd)
    }

    /// **`Alt+Shift+↓` reaches the lane of the preview body and is consumed as one step of the
    /// rectangle** (#2050). `Alt+↓` without `Shift` (the dropdown on the Omnibar, the binding
    /// table in the list) passes through in this lane — a demonstration of the promise to
    /// distinguish `Alt+←` / `Alt+→` by the presence of `Shift`.
    #[test]
    fn alt_shift_arrow_reaches_the_preview_block_lane() {
        use crate::presentation::components::preview_host::NFPV_BLOCK_STEP;
        use crate::presentation::components::preview_host::block_selection::BlockStep;

        for (shift, expected) in [
            (
                true,
                (
                    true,
                    vec![Sent::Other(NFPV_BLOCK_STEP, BlockStep::Down.to_wparam())],
                ),
            ),
            (false, (false, vec![])),
        ] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, body_hwnd) = state_with_text_body();
            let provider = RecordingProvider::new();
            provider.set_focus(body_hwnd);
            provider.set_parent(body_hwnd, main_hwnd);
            if shift {
                provider.press_shift();
            }

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&syskey_msg(body_hwnd, VK_DOWN.0)) };

            assert_eq!((consumed, provider.take_sent()), expected, "shift={shift}");
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// The keystrokes of a word reach the bar. If the position where the allowlist is looked up is
    /// wrong and picks up even character keys, this fails.
    ///
    /// `F` is an unassigned free key in the list, and `/` is the key that opens the search on the
    /// body side; both must be **just characters** inside the bar.
    #[test]
    fn typing_still_reaches_the_find_bar() {
        use crate::presentation::keyboard::constants::KEY_SLASH;

        for vkey in [VK_F.0, KEY_SLASH] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, find_hwnd) = state_with_open_find_bar();
            let provider = RecordingProvider::new();
            provider.set_focus(find_hwnd);
            provider.set_parent(find_hwnd, main_hwnd);

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(find_hwnd, vkey)) };

            assert!(
                !consumed,
                "vkey={vkey:#x} should be handed to the input field"
            );
            assert!(provider.take_sent().is_empty(), "vkey={vkey:#x}");
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// **Keys inside the floating separate window (#1443) reach the preview lane of the main
    /// window.**
    ///
    /// The separate window is not a child of the main window, so with only the focus gate
    /// (`is_child(main, focus)`) they would pass through. Fails when: `in_floating_preview` is
    /// dropped (in the separate window `F3`, advancing, `/` and `Esc` do not work at all), or
    /// `floating_window` is forgotten to be filled in (`→` goes back to passing through, the same
    /// as the right dock). As a control, a key with the same focus is not handled when there is no
    /// separate window.
    #[test]
    fn keys_inside_the_floating_preview_reach_the_preview_lane() {
        use crate::presentation::components::menu::IDM_PREVIEW_NEXT;
        use crate::presentation::components::preview_host::{
            PreviewColors, PreviewContent, PreviewHost,
        };
        use crate::presentation::components::preview_window::PreviewWindow;
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        for floating in [true, false] {
            let owner = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!(""),
                    WS_OVERLAPPEDWINDOW,
                    -32000,
                    -32000,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("owner");
            let colors =
                PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
            let mut host = PreviewHost::create(owner, colors).expect("preview host");
            host.set_content(PreviewContent::Meta {
                icon_path: None,
                title: "a.bin".into(),
                lines: vec![],
            });
            let window = PreviewWindow::create(
                owner,
                &mut host,
                RECT {
                    left: -32000,
                    top: -32000,
                    right: -31600,
                    bottom: -31700,
                },
                false,
                false,
            )
            .expect("separate window");

            let main_hwnd = test_hwnd(1);
            let provider = RecordingProvider::new();
            provider.set_focus(host.hwnd());
            if floating {
                provider.set_parent(host.hwnd(), window.hwnd());
            }
            let mut state = create_test_state();
            let host_hwnd = host.hwnd();
            state.ui.ui_components.preview_host = Some(host);
            state.ui.ui_components.preview_window = floating.then_some(window);
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(host_hwnd, VK_RIGHT.0)) };

            if floating {
                assert!(
                    consumed,
                    "→ in the separate window is consumed as the advance"
                );
                assert_eq!(provider.take_sent(), vec![Sent::Command(IDM_PREVIEW_NEXT)]);
            } else {
                assert!(!consumed, "focus outside the main window passes through");
                assert!(provider.take_sent().is_empty());
            }
            drop(state_box);
            unsafe {
                let _ = DestroyWindow(owner);
            }
        }
    }

    // ===== The second stroke of a two-stroke sequence (#1351) =====

    /// Treatment of a keystroke during the wait: a modifier key keeps the wait, a keystroke to the
    /// list / tree is forwarded, and one outside it resolves the wait.
    #[test]
    fn pending_key_action_by_target_and_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_CONVERT, VK_F4, VK_LCONTROL, VK_NUMLOCK, VK_OEM_AUTO, VK_OEM_ENLW, VK_PROCESSKEY,
            VK_SPACE,
        };
        for vk in [
            VK_CONTROL.0,
            VK_LCONTROL.0,
            VK_SHIFT.0,
            VK_MENU.0,
            VK_PROCESSKEY.0,
            VK_NUMLOCK.0,
            VK_CONVERT.0,
            VK_OEM_AUTO.0,
            VK_OEM_ENLW.0,
        ] {
            for in_view in [true, false] {
                assert_eq!(
                    pending_key_action(in_view, vk, false, false),
                    PendingKeyAction::Keep,
                    "{vk:#x}"
                );
            }
        }
        let act = pending_key_action;
        assert_eq!(act(true, VK_F.0, false, false), PendingKeyAction::Forward);
        assert_eq!(act(false, VK_F.0, false, false), PendingKeyAction::Cancel);
        // Even combined with `Alt`, an ordinary key is the second stroke.
        assert_eq!(act(true, VK_F.0, true, false), PendingKeyAction::Forward);
        // Holding down the first stroke (repeat) keeps the wait and is discarded.
        assert_eq!(act(true, VK_F.0, false, true), PendingKeyAction::Swallow);
        // `Alt+F4` / `Alt+Space` resolve the wait and pass to the OS (reserved keys). A plain `F4`
        // is the second stroke.
        assert_eq!(act(true, VK_F4.0, true, false), PendingKeyAction::Cancel);
        assert_eq!(act(true, VK_SPACE.0, true, false), PendingKeyAction::Cancel);
        assert_eq!(act(true, VK_F4.0, false, false), PendingKeyAction::Forward);
    }

    /// Holding down the first stroke (key repeat) is not passed to the later stages (a review
    /// finding of PR#2345). `X` is a key with a default binding, so if it were passed on, the
    /// intercept lane of the list would forward it to dispatch and resolve the wait as the second
    /// stroke. The pure decision function alone cannot detect this leak into the later stage.
    #[test]
    fn a_repeat_of_the_prefix_is_swallowed_and_keeps_waiting() {
        fn repeat_msg(hwnd: HWND, vkey: u16) -> MSG {
            MSG {
                lParam: LPARAM(1 << 30),
                ..key_msg(hwnd, vkey)
            }
        }
        let (consumed, sent, pending) = press_while_pending(true, repeat_msg, b'X' as u16, false);
        assert!(consumed, "the repeat falls to the control default");
        assert!(
            sent.is_empty(),
            "the repeat was forwarded to dispatch: {sent:?}"
        );
        assert!(pending);
    }

    /// `Alt+F4` while waiting is not swallowed; it resolves the wait and passes to the default
    /// handling (closing the window).
    #[test]
    fn alt_f4_while_pending_reaches_the_default_handling() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        let (consumed, sent, pending) = press_while_pending(true, syskey_msg, VK_F4.0, false);
        assert!(
            !consumed,
            "consuming Alt+F4 makes the window impossible to close"
        );
        assert!(sent.is_empty());
        assert!(!pending);
    }

    /// Passes a `MSG` through with the list focused and waiting for the second stroke, and returns
    /// `(whether it was consumed, the send record, whether it is still waiting)`.
    fn press_while_pending(
        focus_in_list: bool,
        msg: fn(HWND, u16) -> MSG,
        vkey: u16,
        shift: bool,
    ) -> (bool, Vec<Sent>, bool) {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        let focus = if focus_in_list { lv_hwnd } else { main_hwnd };
        provider.set_focus(focus);
        provider.set_parent(lv_hwnd, main_hwnd);
        if shift {
            provider.set_key_state(VK_SHIFT.0 as i32, -1);
        }

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        state.ui.pending_prefix.set(Some(
            crate::presentation::windows::window_state::PendingPrefix {
                chord: Chord {
                    key: b'X' as u16,
                    ctrl: false,
                    shift: false,
                    alt: false,
                },
                scope: Scope::List,
            },
        ));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);
        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let consumed = unsafe { filter.process_keydown(&msg(focus, vkey)) };
        let still_pending = state_box.ui.pending_prefix.get().is_some();
        (consumed, provider.take_sent(), still_pending)
    }

    /// A key of the pass-through set (`↓`) is also forwarded as the second stroke. It is a key
    /// that passes through to the control default when not waiting
    /// (`test_navigation_keys_pass_through`), so if this is dropped, arrows cannot be used as the
    /// second stroke of a two-stroke sequence, and typing one only moves the cursor of the list.
    #[test]
    fn pending_prefix_forwards_a_pass_through_key() {
        let (consumed, sent, pending) = press_while_pending(true, key_msg, VK_DOWN.0, false);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_DOWN.0)]);
        assert!(pending, "taking out the wait is the job of dispatch");
    }

    /// Picked up before the global tier: if `F1` (the shortcut list that the global tier opens
    /// directly with `WM_COMMAND` as a focus-independent command) is the second stroke, the
    /// command is not sent and it is passed to dispatch as a key. Until #2585 this was checked with
    /// `Shift+Q` (Cloud Management), which the global tier had hard-coded.
    #[test]
    fn pending_prefix_is_taken_before_the_global_stage() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F1;
        let (consumed, sent, _) = press_while_pending(true, key_msg, VK_F1.0, false);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_F1.0)]);
    }

    /// A second stroke combined with `Alt` (`WM_SYSKEYDOWN`) is forwarded too. A key with no Alt
    /// binding passes through to the menu mnemonic when not waiting.
    #[test]
    fn pending_prefix_forwards_an_alt_second_stroke() {
        let (consumed, sent, _) = press_while_pending(true, syskey_msg, VK_F.0, false);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_F.0)]);
    }

    /// The press of a modifier key (the `Ctrl` of `Ctrl+K`) does not resolve the wait.
    #[test]
    fn modifier_down_keeps_the_pending_prefix() {
        let (_, sent, pending) = press_while_pending(true, key_msg, VK_CONTROL.0, false);
        assert!(pending);
        assert!(!sent.contains(&Sent::KeyEvent(VK_CONTROL.0)));
    }

    /// A keystroke outside the list / tree resolves the wait and flows to normal handling (here the
    /// `Tab` of the global tier).
    #[test]
    fn a_key_outside_the_views_cancels_the_pending_prefix() {
        let (consumed, sent, pending) = press_while_pending(false, key_msg, VK_TAB.0, false);
        assert!(
            !pending,
            "a character typed into the address bar etc. becomes the second stroke"
        );
        assert!(consumed);
        assert_eq!(
            sent,
            vec![Sent::KeyEvent(VK_TAB.0)],
            "the normal Tab handling does not run"
        );
    }
}
