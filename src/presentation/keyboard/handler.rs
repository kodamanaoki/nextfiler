//! Keyboard event handler
//!
//! Handles the keyboard events of the whole application.

use super::binding;
use super::constants;
use crate::presentation::command_handler::CommandHandler;
use crate::presentation::windows::window_state::{
    KeyPrefixController, PendingPrefix, StatusUiController,
};
use crate::presentation::windows::window_state::{SearchController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};

/// A struct that bundles the context information needed to process a key event.
pub struct KeyEventContext {
    pub vkey: u16,
    pub ctrl_pressed: bool,
    pub shift_pressed: bool,
    /// `Alt` is pressed (#1037). A key combined with `Alt` arrives as `WM_SYSKEYDOWN`, and
    /// [`KeyEventFilter`](crate::presentation::key_event_filter) forwards it here with a
    /// synchronous `SendMessage`, so the [`GetKeyState`] read at the destination still reflects the
    /// state at the time of that keystroke.
    pub alt_pressed: bool,
    pub is_tree_focused: bool,
    /// Whether `GetFocus` is on the list (the active tab of the active pane) or the tree (#2293).
    /// Used to decide whether to accept operations that work only during a search (`Ctrl+Space`
    /// etc., `keyboard/search.rs`).
    pub in_view_focus: bool,
}

impl KeyEventContext {
    fn new(state: &WindowState, vkey: u16) -> Self {
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift_pressed = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let alt_pressed = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let focus_hwnd = unsafe { GetFocus() };
        let is_tree_focused = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| focus_hwnd == tv.get_handle())
            .unwrap_or(false);
        let is_list_focused = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|lv| focus_hwnd == lv.get_handle())
            .unwrap_or(false);
        Self {
            vkey,
            ctrl_pressed,
            shift_pressed,
            alt_pressed,
            is_tree_focused,
            in_view_focus: is_tree_focused || is_list_focused,
        }
    }

    /// Focus context -> the [`Scope`](binding::Scope) of the binding table.
    /// If the tree does not have focus, it is treated as the list (keys on the address bar /
    /// Omnibar are dispatched to a different handler by
    /// [`KeyEventFilter`](crate::presentation::key_event_filter) in the first place, so they never
    /// reach here).
    fn scope(&self) -> binding::Scope {
        if self.is_tree_focused {
            binding::Scope::Tree
        } else {
            binding::Scope::List
        }
    }

    /// Modifiers held down + virtual key -> chord.
    fn chord(&self) -> binding::Chord {
        binding::Chord {
            key: self.vkey,
            ctrl: self.ctrl_pressed,
            shift: self.shift_pressed,
            alt: self.alt_pressed,
        }
    }

    /// The Command ID (`IDM_*`) resolved in this context. `None` if unbound.
    fn command(&self) -> Option<usize> {
        binding::command_for(self.chord(), self.scope())
    }
}

/// Whether the key that ended the incremental search is consumed there (#2276).
///
/// Only `Esc` is `true` — it is the cancellation of the search itself, so it is not passed to the
/// later stage (exit confirmation). The others (`Enter` / `Tab` / command keys, etc.) end the
/// search and then go on to their normal processing. However, while an internal drag and drop or
/// a rubber-band selection is in progress (`pointer_capture_active`), `Esc` is also passed to the
/// later stage — a search does not end by mouse operation, so the two can coexist. Aborting with
/// the same keystroke as before takes priority over leaving behind a drag that still holds the
/// capture.
fn consumed_by_search_end(vkey: u16, pointer_capture_active: bool) -> bool {
    vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 && !pointer_capture_active
}

/// How to handle the second stroke of a two-stroke sequence (#1351).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PendingOutcome {
    /// `Esc`: only cancels the pending state (it is not passed to the later exit confirmation,
    /// etc.).
    Cancel,
    /// Runs the assigned command.
    Run(usize),
    /// Nothing is assigned. Clears the pending state and notifies (the second stroke is not
    /// treated as a single stroke of its own).
    Undefined,
}

/// A pure function that decides what to do from the first stroke being waited on and the second
/// stroke (#1351).
///
/// **An undefined second stroke is not replayed as a single stroke.** If it were replayed, a
/// mistyped second stroke would run as a different command (`K` would be New Folder). The user
/// is typing with the intent of being "in the middle of a two-stroke sequence", so it is safer
/// to notify and stop.
fn pending_outcome(
    table: &[binding::Binding],
    pending: PendingPrefix,
    second: binding::Chord,
) -> PendingOutcome {
    if second.key == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 {
        return PendingOutcome::Cancel;
    }
    match binding::sequence_command_in(table, pending.chord, second, pending.scope) {
        Some(id) => PendingOutcome::Run(id),
        None => PendingOutcome::Undefined,
    }
}

/// The keyboard event handler struct.
pub struct KeyboardHandler;

impl KeyboardHandler {
    /// Handles an application key event.
    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to handle key events.
    pub unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
    ) -> LRESULT {
        let ctx = KeyEventContext::new(state, vkey);
        Self::dispatch(state, window, &ctx)
    }

    fn dispatch(state: &mut WindowState, window: HWND, ctx: &KeyEventContext) -> LRESULT {
        // 00. The second stroke of a two-stroke sequence (#1351). Take it before any special
        //     tier — `/`, `:`, `S`, `Enter`, `Tab` and the start key of the incremental search
        //     can also be used as the second stroke, so if it were passed down, each of those
        //     tiers would steal it. That it reaches here at all is guaranteed by `KeyEventFilter`,
        //     which forwards it before the global tier.
        //
        //     The exception is `Esc` while an internal drag and drop or a rubber-band selection
        //     is in progress (the same decision as `consumed_by_search_end` of #2276). The pending
        //     state is cleared and then it is passed to the later stage, and the same keystroke
        //     also aborts the drag — if it were consumed by canceling the pending state, a drag
        //     that still holds the capture would be left behind.
        if let Some(pending) = KeyPrefixController::take(state) {
            use crate::presentation::itemviews::item_list_view::{
                is_drag_in_progress, is_rubber_band_in_progress,
            };
            let outcome = pending_outcome(&binding::effective(), pending, ctx.chord());
            let esc_aborts_pointer = outcome == PendingOutcome::Cancel
                && (is_drag_in_progress() || is_rubber_band_in_progress());
            if !esc_aborts_pointer {
                return Self::finish_pending_prefix(state, window, pending, ctx.chord(), outcome);
            }
        }

        // 0. Start the instant filter ('/'). Reaches here only when the list/tree has focus (#642 /
        //    Omnibar #644). It is processed before the search so that '/' is not passed on to the
        //    search input. When the tree has focus it filters the tree (#1447); otherwise it
        //    filters the list. `activate_for_focus` owns that dispatch.
        if ctx.vkey == constants::KEY_SLASH && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate_for_focus(state, window);
            return LRESULT(0);
        }

        // 0b. Start the command palette (':'). Reaches here only when the list/tree has focus (#42
        //     / Omnibar #644).
        if ctx.vkey == constants::KEY_COLON && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate_command(state, window);
            return LRESULT(0);
        }

        // 1. Search handler: if nothing matches, cancel the search. When a search is in progress
        //    and a non-letter command key is pressed, the search is also ended here (this subsumes
        //    the former is_command_key end processing after Tab).
        if let Some(res) = Self::handle_search(state, window, ctx.chord(), ctx.in_view_focus) {
            return res;
        } else if state.ui.search_state.is_searching {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
            // Esc is consumed by canceling the search alone (#2276). If it were dropped to tier 2,
            // the same keystroke would also open the exit confirmation. For Enter / Tab / command
            // keys, the intent is "end the search and then process that key".
            use crate::presentation::itemviews::item_list_view::{
                is_drag_in_progress, is_rubber_band_in_progress,
            };
            if consumed_by_search_end(
                ctx.vkey,
                is_drag_in_progress() || is_rubber_band_in_progress(),
            ) {
                return LRESULT(0);
            }
        }

        // 1b. Start the search mode ('S'). Reaches here only when the list/tree has focus (#649 /
        //     Omnibar #644). S is a letter, so it is judged after the incremental search (the
        //     forward start modifier + letter / adding a character during a search), so that it
        //     does not break the 's' typed during a search (adding a matching word). Like '/' and
        //     ':', Shift is not looked at. By default `Shift+S` is consumed first by tier 1 as the
        //     start of the search (#2585), so `Shift+S` is received here only in a configuration
        //     where the start modifier was changed to something other than `Shift`.
        if ctx.vkey == constants::KEY_S && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
            return LRESULT(0);
        }

        // 2. Enter / Backspace / Tab / Esc. Because they form a focus-context cascade — Omnibar
        //    mode coordination, exit confirmation, aborting a drag and drop — they are not put
        //    in the fixed chord -> command binding table and are handled on the special tier.
        if let Some(res) = Self::handle_navigation(state, window, ctx.vkey, ctx.shift_pressed) {
            return res;
        }

        // 3. chord -> Command ID -> WM_COMMAND (#878 binding table).
        //    A single lookup that replaces the 3 layers (intercept decision / order-dependent
        //    pipeline / per-purpose match). The scope is decided by the focus, the Command ID is
        //    looked up, and it joins the WM_COMMAND route. Unbound keys (E/P/U etc. in the tree)
        //    are only consumed by the LRESULT(0) below = equivalent to the current "swallowing".
        //
        //    **Call the dispatcher directly** (#1896). If it were routed to the own window with
        //    `SendMessageW(window, WM_COMMAND, …)`, the receiving `WM_COMMAND` arm would build
        //    another `&mut WindowState` from `GWLP_USERDATA`, and it would overlap with the
        //    exclusive reference to `state` held here. The only place that handles `WM_COMMAND` is
        //    the final `match` of `main_window.rs`, so a direct call and a send are equivalent
        //    (the `WM_APPCOMMAND` arm of `input.rs` also calls it directly in the same form).
        //    The first stroke of a two-stroke sequence (#1351) is checked before the single-stroke
        //    lookup. The merge removes single strokes with the same chord as a prefix, so the order
        //    does not change the result, but entering the pending state here removes the need to
        //    consider the chance of falling to a single stroke through the modifier fallback
        //    (`Shift+F2` -> `F2`). The judgment is exact match only (`Shift+F2` does not start the
        //    two-stroke sequence of `F2`).
        //    It enters the pending state only when the list / tree has focus. The global tier
        //    forwards `Ctrl`+tab operations regardless of the focus, so if one pressed in the
        //    address bar became a first stroke, it would be an empty keystroke whose pending state
        //    is merely cleared by the next character typed into the address bar.
        if ctx.in_view_focus && binding::is_prefix(ctx.chord(), ctx.scope()) {
            KeyPrefixController::begin(state, ctx.chord(), ctx.scope());
            return LRESULT(0);
        }
        if let Some(id) = ctx.command() {
            unsafe {
                CommandHandler::handle(window, state, WPARAM(id), LPARAM(0));
            }
            return LRESULT(0);
        }

        LRESULT(0)
    }

    /// Finishes the two-stroke sequence with the first stroke that was being waited on and the
    /// second stroke that arrived (#1351). The caller has already taken out the pending state
    /// (Part 0 has also been put back).
    fn finish_pending_prefix(
        state: &mut WindowState,
        window: HWND,
        pending: PendingPrefix,
        second: binding::Chord,
        outcome: PendingOutcome,
    ) -> LRESULT {
        match outcome {
            PendingOutcome::Cancel => {}
            PendingOutcome::Run(id) => unsafe {
                CommandHandler::handle(window, state, WPARAM(id), LPARAM(0));
            },
            PendingOutcome::Undefined => {
                let keys = binding::parse::display_sequence(pending.chord, Some(second));
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(
                        crate::presentation::components::toast_notification::ToastOptions::info(
                            crate::fl!("toast-key-sequence-undefined", keys = keys),
                        ),
                    );
                }
            }
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::constants::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_F2, VK_F5, VK_F7, VK_INSERT, VK_SPACE,
    };

    /// Looks up, in one go, from the focus position + modifiers to the Command ID that the binding
    /// table resolves (#895). The same route as tier 3 of `dispatch` (just before it is put on
    /// `WM_COMMAND`).
    fn resolve(vkey: u16, ctrl: bool, shift: bool, tree_focused: bool) -> Option<usize> {
        KeyEventContext {
            vkey,
            ctrl_pressed: ctrl,
            shift_pressed: shift,
            alt_pressed: false,
            is_tree_focused: tree_focused,
            in_view_focus: false,
        }
        .command()
    }

    /// The `Alt` variant of [`resolve`] (#1037). A key combined with `Alt` arrives as
    /// `WM_SYSKEYDOWN` and comes here through the forwarding of
    /// [`KeyEventFilter`](crate::presentation::key_event_filter).
    fn resolve_with_alt(vkey: u16, tree_focused: bool) -> Option<usize> {
        KeyEventContext {
            vkey,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: true,
            is_tree_focused: tree_focused,
            in_view_focus: false,
        }
        .command()
    }

    /// Of the keys that ended the search, only `Esc` is consumed there (#2276).
    /// If `Esc` falls through, the same keystroke opens the exit confirmation, and if other keys
    /// are consumed too, "end the search and then run the command" (incremental_search.md) breaks.
    #[test]
    fn only_escape_is_consumed_by_search_end() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB,
        };
        assert!(
            consumed_by_search_end(VK_ESCAPE.0, false),
            "Esc is consumed by ending the search alone"
        );
        assert!(
            !consumed_by_search_end(VK_ESCAPE.0, true),
            "while a drag and drop or rubber-band selection is in progress, Esc is also passed to tier 2 to abort the drag"
        );
        for (vk, name) in [
            (VK_RETURN.0, "Enter"),
            (VK_BACK.0, "Backspace (synthesized key of toolbar \"↑\")"),
            (VK_TAB.0, "Tab"),
            (VK_DELETE.0, "Delete"),
            (VK_F5.0, "F5"),
            (VK_SPACE.0, "Space"),
            (VK_DOWN.0, "Down"),
        ] {
            assert!(
                !consumed_by_search_end(vk, false),
                "{name} goes on to its normal processing after the search ends"
            );
        }
    }

    /// `Esc` during a search ends the search and is consumed in tier 1 of `dispatch`, and does not
    /// go on to tier 2 (`handle_escape_key`) (#2276). The exit confirmation is posted, so it
    /// cannot be told apart by the return value — the observation point is that tier 2 clears the
    /// held filter (#1347). If the early return of tier 1 is removed, the hold is released and
    /// this fails. As a control, it also checks that `Esc` without a search reaches tier 2 and
    /// clears the hold.
    #[test]
    fn escape_during_search_ends_search_without_reaching_the_exit_cascade() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("a".into());
        let window = HWND::default();
        let esc = KeyEventContext {
            vkey: VK_ESCAPE.0,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: false,
            is_tree_focused: false,
            in_view_focus: false,
        };
        let held = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .clone()
        };

        state.ui.search_state.is_searching = true;
        KeyboardHandler::dispatch(&mut state, window, &esc);
        assert!(!state.ui.search_state.is_searching, "the search ends");
        assert_eq!(
            held(&state).as_deref(),
            Some("a"),
            "consumed by canceling the search alone; does not go on to tier 2 (clearing the hold, exit confirmation)"
        );

        KeyboardHandler::dispatch(&mut state, window, &esc);
        assert_eq!(held(&state), None, "Esc without a search reaches tier 2");
    }

    /// One row of the table: `(vkey, ctrl, shift, tree focus, expected Command ID, description)`.
    type Case = (u16, bool, bool, bool, Option<usize>, &'static str);

    /// The table "chord x focus state -> resolved Command ID" (#895).
    /// One table covers that the same key becomes a different command depending on the focus and
    /// that a key is bound on only one side.
    #[test]
    fn chord_and_focus_resolve_to_command_id_table() {
        let cases: &[Case] = &[
            // --- Keys that become a different command depending on the focus ---
            (
                KEY_I,
                false,
                false,
                false,
                Some(menu::IDM_FILE_INFO),
                "I on the list is file information",
            ),
            (
                KEY_I,
                false,
                false,
                true,
                Some(menu::IDM_TREE_INFO),
                "I in the tree is folder information",
            ),
            (
                KEY_A,
                false,
                false,
                false,
                Some(menu::IDM_FILE_PROPERTIES),
                "A on the list is properties",
            ),
            (
                KEY_A,
                false,
                false,
                true,
                Some(menu::IDM_TREE_ATTRIBUTES),
                "A in the tree is attributes",
            ),
            (
                KEY_T,
                false,
                false,
                false,
                Some(menu::IDM_FILE_TIMESTAMP),
                "T on the list is timestamp",
            ),
            (
                KEY_T,
                false,
                false,
                true,
                Some(menu::IDM_TREE_TIMESTAMP),
                "T in the tree is also timestamp (a different command)",
            ),
            // --- Keys independent of the focus ---
            (
                KEY_K,
                false,
                false,
                false,
                Some(menu::IDM_DIR_NEW),
                "K is new folder",
            ),
            (
                KEY_K,
                false,
                false,
                true,
                Some(menu::IDM_DIR_NEW),
                "the same in the tree",
            ),
            (
                VK_DELETE.0,
                false,
                false,
                true,
                Some(menu::IDM_EDIT_DELETE),
                "Delete is delete regardless of the focus",
            ),
            (
                VK_DELETE.0,
                false,
                true,
                false,
                Some(menu::IDM_EDIT_DELETE_PERMANENT),
                "Shift+Delete is permanent deletion",
            ),
            (
                VK_F5.0,
                false,
                true,
                false,
                Some(menu::IDM_VIEW_REFRESH),
                "a key without a Shift-only binding ignores Shift (Shift+letter is reserved for the search, so F5 is used)",
            ),
            (
                KEY_K,
                true,
                false,
                false,
                Some(menu::IDM_TRANSFER_REGISTERED_COPY),
                "Ctrl+K on the list transfers to a bookmark (moved away from Shift+C in #2585)",
            ),
            (
                KEY_K,
                true,
                false,
                true,
                None,
                "in the tree it does not match the List-only binding, and Ctrl+letter does not fall to K (new folder)",
            ),
            (
                VK_INSERT.0,
                true,
                false,
                false,
                Some(menu::IDM_TAB_NEW),
                "Ctrl+Insert is add tab",
            ),
            // --- Bound with only one of the focuses (the other is a no-op that only consumes) ---
            (
                KEY_E,
                false,
                false,
                false,
                Some(menu::IDM_FILE_EDIT),
                "E is List-only",
            ),
            (
                KEY_E,
                false,
                false,
                true,
                None,
                "E in the tree is unbound (it is intercepted but nothing happens)",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                false,
                Some(menu::IDM_SELECT_TOGGLE),
                "Space is List-only",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                true,
                None,
                "Space in the tree is unbound",
            ),
            // --- Rename has two entry points (#899) ---
            (
                VK_F2.0,
                false,
                false,
                false,
                Some(menu::IDM_EDIT_RENAME_INLINE),
                "F2 is edit in place (follows Explorer)",
            ),
            (
                KEY_R,
                false,
                false,
                false,
                Some(menu::IDM_EDIT_RENAME),
                "R is the conventional dialog (coexists)",
            ),
            (
                VK_F2.0,
                false,
                false,
                true,
                Some(menu::IDM_EDIT_RENAME_INLINE),
                "the same command with the tree focused (falling to the dialog when it cannot start is the executor's decision)",
            ),
            // --- Refresh (#1044) ---
            (
                VK_F5.0,
                false,
                false,
                false,
                Some(menu::IDM_VIEW_REFRESH),
                "F5 is refresh to the latest information (re-enumeration of the active pane)",
            ),
            (
                VK_F5.0,
                false,
                false,
                true,
                Some(menu::IDM_VIEW_REFRESH),
                "the same command with the tree focused (the target is the active pane)",
            ),
            // --- Unassigned --- `F6` became the default key of `focus-other-pane` in #1404, so
            // the representative unbound key was moved to `F7`.
            (
                VK_F7.0,
                false,
                false,
                false,
                None,
                "an unassigned chord does not resolve with any focus",
            ),
            (VK_F7.0, false, false, true, None, "the same in the tree"),
        ];

        for (vkey, ctrl, shift, tree_focused, expected, why) in cases {
            assert_eq!(
                resolve(*vkey, *ctrl, *shift, *tree_focused),
                *expected,
                "vkey={vkey:#x} ctrl={ctrl} shift={shift} tree={tree_focused}: {why}"
            );
        }
    }

    /// History back / forward (#1037). `Alt+←` / `Alt+→` resolve to the same command with either
    /// the list or the tree focused, and `←` / `→` without `Alt` stay unbound, as the control's
    /// default. `Alt` + a command key also does not turn into the plain command through the
    /// fallback.
    #[test]
    fn alt_arrows_resolve_to_history_commands() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT};
        for tree_focused in [false, true] {
            assert_eq!(
                resolve_with_alt(VK_LEFT.0, tree_focused),
                Some(menu::IDM_NAV_BACK)
            );
            assert_eq!(
                resolve_with_alt(VK_RIGHT.0, tree_focused),
                Some(menu::IDM_NAV_FORWARD)
            );
            assert_eq!(resolve(VK_LEFT.0, false, false, tree_focused), None);
            assert_eq!(resolve(VK_RIGHT.0, false, false, tree_focused), None);
            // The history list popup (#1389). `Alt+↓` is also in the same exact-match lane.
            assert_eq!(
                resolve_with_alt(VK_DOWN.0, tree_focused),
                Some(menu::IDM_NAV_HISTORY_LIST)
            );
            assert_eq!(resolve(VK_DOWN.0, false, false, tree_focused), None);
            // Alt+K does not steal the menu bar mnemonic (it does not turn into K = new folder).
            assert_eq!(resolve_with_alt(KEY_K, tree_focused), None);
        }
    }

    /// The tab list popup (#1392). `Ctrl+↓` resolves to the same command with either the list or
    /// the tree focused, and a plain press of `↓` stays unbound. `Ctrl+Shift+↓` falls to the same
    /// command through the `Shift` fallback of `command_for` (the same rule as other
    /// `Ctrl`-only bindings) — what actually keeps it from being consumed is that the per-control
    /// exact-match lane (the pass-through set does not allow the fallback,
    /// `pass_through_keys_are_stolen_only_on_an_exact_default_binding`) stops it beforehand.
    #[test]
    fn ctrl_down_resolves_to_the_tab_list() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;
        for tree_focused in [false, true] {
            assert_eq!(
                resolve(VK_DOWN.0, true, false, tree_focused),
                Some(menu::IDM_TAB_LIST)
            );
            assert_eq!(resolve(VK_DOWN.0, false, false, tree_focused), None);
            assert_eq!(
                resolve(VK_DOWN.0, true, true, tree_focused),
                Some(menu::IDM_TAB_LIST)
            );
        }
    }

    /// The correspondence focus context -> scope (the premise of the table).
    #[test]
    fn focus_selects_the_binding_scope() {
        let ctx = |tree| KeyEventContext {
            vkey: KEY_K,
            ctrl_pressed: false,
            shift_pressed: false,
            alt_pressed: false,
            is_tree_focused: tree,
            in_view_focus: false,
        };
        assert_eq!(ctx(true).scope(), binding::Scope::Tree);
        assert_eq!(
            ctx(false).scope(),
            binding::Scope::List,
            "a focus other than the tree is treated as the list"
        );
    }

    // ===== The second stroke of a two-stroke sequence (#1351) =====

    fn plain(key: u16) -> binding::Chord {
        binding::Chord {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    /// The effective table with `"X K" = "new-folder"` assigned.
    fn table_with_x_k() -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "X K".to_string(),
                    KeybindingEntry::Command("new-folder".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        binding::merge::build_effective(&config).table
    }

    fn pending_x() -> PendingPrefix {
        PendingPrefix {
            chord: plain(KEY_X),
            scope: binding::Scope::List,
        }
    }

    /// An assigned second stroke runs, `Esc` cancels, and anything else is "undefined".
    ///
    /// Undefined is distinguished from `Cancel` in order to notify. That **there is no branch that
    /// replays it as a single stroke** is checked with a key that has a default binding as a
    /// single stroke (`N` = new file) — checking with a free key cannot tell the difference,
    /// because nothing happens even if it is replayed.
    #[test]
    fn pending_outcome_runs_cancels_or_reports() {
        let table = table_with_x_k();
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_K)),
            PendingOutcome::Run(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            pending_outcome(
                &table,
                pending_x(),
                plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0)
            ),
            PendingOutcome::Cancel
        );
        // `N` (new file) has a default binding as a single stroke. As a second stroke it is
        // undefined.
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_N)),
            PendingOutcome::Undefined
        );
    }

    /// `Esc` with modifiers also cancels (if `Shift+Esc` etc. could not leave the two-stroke
    /// sequence, an "undefined" toast would be shown).
    #[test]
    fn escape_with_modifiers_still_cancels() {
        let table = table_with_x_k();
        let shift_esc = binding::Chord {
            shift: true,
            ..plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0)
        };
        assert_eq!(
            pending_outcome(&table, pending_x(), shift_esc),
            PendingOutcome::Cancel
        );
    }

    /// The second stroke is looked up with the scope at the time the pending state was entered (a
    /// two-stroke sequence started in the tree is not resolved with the list's table).
    #[test]
    fn pending_outcome_uses_the_scope_of_the_first_stroke() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "tree".to_string(),
                    KeybindingEntry::Section(
                        [("X K".to_string(), "refresh".to_string())]
                            .into_iter()
                            .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = binding::merge::build_effective(&config).table;
        let tree = PendingPrefix {
            scope: binding::Scope::Tree,
            ..pending_x()
        };
        assert_eq!(
            pending_outcome(&table, tree, plain(KEY_K)),
            PendingOutcome::Run(menu::IDM_VIEW_REFRESH)
        );
        assert_eq!(
            pending_outcome(&table, pending_x(), plain(KEY_K)),
            PendingOutcome::Undefined
        );
    }
}
