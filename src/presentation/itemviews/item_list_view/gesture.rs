//! Mouse gestures of `ItemListView` (#1436).
//!
//! Tracks the direction sequence ([`GestureTracker`]) of moving with the right button held down,
//! and runs the command assigned to the sequence at the moment of release. Recognizing the
//! direction sequence and resolving the command are held by the side that does not depend on Win32
//! (`domain::mouse_gesture` and `keyboard::binding`); this file is responsible only for the
//! capture, the trail chip and posting the run.
//!
//! ## Division of labor with the right drag (#590)
//!
//! If the press position is a drag candidate row, the default (`on_items = "drag"`) enters the
//! pending state of the right drag (`DndState::rdrag`) as before and does not start a gesture. Only
//! a press on the margin, the checkbox, the expand glyph or `..`, and a press on a row with
//! `on_items = "gesture"`, come here.
//!
//! ## Release without any stroke established
//!
//! It is treated as an ordinary right click and shows the context menu. The coordinates attached
//! are the **press point** (for the same reason as #1742. The selection is aligned to the row at
//! the time of the press, so attaching the release position could make the receiver's re-hit-test
//! point at a different row).

use super::*;
use crate::domain::mouse_gesture::{DEFAULT_STROKE_PX_96DPI, Gesture, GestureTracker};
use crate::presentation::command_registry::{self, Scope};
use crate::presentation::components::info_tip::InfoTipContent;
use crate::presentation::keyboard::binding;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_COMMAND};

/// The state while a gesture is being tracked. Set on `WM_RBUTTONDOWN`, discarded on
/// `WM_RBUTTONUP` / `WM_CAPTURECHANGED`.
pub(super) struct Pending {
    tracker: GestureTracker,
    /// The press point (screen coordinates). Attached to the context menu when no stroke was
    /// established.
    start: POINT,
    /// The drag candidate row at the press position (`Some` only when a row was pressed with
    /// `on_items = "gesture"`). When no stroke was established, this row is selected alone, the
    /// same as on the release of a pending right drag.
    grabbed: Option<usize>,
}

#[cfg(test)]
impl Pending {
    /// The direction sequence confirmed so far (for tests).
    pub(super) fn gesture_for_test(&self) -> &Gesture {
        self.tracker.gesture()
    }
}

/// What to do on release.
#[derive(Debug, PartialEq)]
pub(super) enum Release {
    /// Run the assigned command.
    Command(usize),
    /// There is a direction sequence but no assignment. Do nothing (no menu either).
    Unassigned,
    /// No stroke was established. Treated as an ordinary right click.
    Click {
        start: POINT,
        grabbed: Option<usize>,
    },
}

/// Decides what to do from the direction sequence at the moment of release. `lookup` maps a
/// direction sequence to a command id.
fn classify(pending: &Pending, lookup: impl Fn(&Gesture) -> Option<usize>) -> Release {
    if !pending.tracker.has_stroke() {
        return Release::Click {
            start: pending.start,
            grabbed: pending.grabbed,
        };
    }
    match lookup(pending.tracker.gesture()) {
        Some(id) => Release::Command(id),
        None => Release::Unassigned,
    }
}

/// Where to route a right-button press.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Press {
    /// Start tracking a gesture.
    Gesture,
    /// Enter the pending state of a right drag (#590).
    RightDrag,
    /// Start neither (as before, `DefWindowProc` shows the right-click menu).
    Plain,
}

/// Dispatches a press. `candidate` is whether the press position is a drag candidate row,
/// `enabled` is whether the gestures have even one assignment, and `on_items` is whether
/// `on_items = "gesture"`.
///
/// **On a row, the default is the right drag.** The gesture takes priority only with
/// `on_items = "gesture"`; if this breaks, the right drag on a row (copy / move) becomes unusable
/// with the default settings.
pub(super) fn route_press(candidate: bool, enabled: bool, on_items: bool) -> Press {
    match (candidate, enabled) {
        (true, true) if on_items => Press::Gesture,
        (true, _) => Press::RightDrag,
        (false, true) => Press::Gesture,
        (false, false) => Press::Plain,
    }
}

/// Decides the dispatch from the settings (looks up the actual arguments of [`route_press`] in the
/// binding table).
pub(super) fn route_press_from_config(candidate: bool) -> Press {
    route_press(
        candidate,
        binding::gestures_enabled(),
        binding::gesture_on_items() == crate::domain::config::GestureOnItems::Gesture,
    )
}

/// Starts tracking on a press. `start` is in screen coordinates.
///
/// **Take the capture first** (the same practice as the tab bar). If the state were set first, the
/// `WM_CAPTURECHANGED` that comes with acquiring the capture could erase the state just set.
pub(super) fn arm(hwnd: HWND, start: POINT, grabbed: Option<usize>) {
    unsafe {
        SetCapture(hwnd);
    }
    if let Some(state) = unsafe { state_mut(hwnd) } {
        // The info tip over a row (#896) is the same window as the trail chip, so collapse it,
        // including its show-wait.
        cancel_info_tip(hwnd, state);
        let stroke = DEFAULT_STROKE_PX_96DPI * state.dpi as i32 / 96;
        state.gesture = Some(Pending {
            tracker: GestureTracker::new((start.x, start.y), stroke),
            start,
            grabbed,
        });
    }
}

/// A move while tracking. `(x, y)` is the client coordinates of `WM_MOUSEMOVE`. When one more
/// direction is added, the trail chip is updated.
///
/// The coordinates are taken from the message, not from `GetCursorPos`. The press point (the
/// `start` of `arm`) also comes from a message, so the coordinate systems agree, and a test can
/// drive it by sending `WM_MOUSEMOVE`.
pub(super) fn on_move(hwnd: HWND, x: i32, y: i32) {
    let mut cur = POINT { x, y };
    let _ = unsafe { ClientToScreen(hwnd, &mut cur) };
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(pending) = state.gesture.as_mut() else {
        return;
    };
    if !pending.tracker.feed((cur.x, cur.y)) {
        return;
    }
    let content = tip_content(pending.tracker.gesture(), state.mode == ViewMode::Tree);
    // The owner of the popup must be a top-level window (this view is a child window).
    let owner = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let (palette, dpi) = (state.tip_palette, state.dpi);
    state
        .info_tip
        .show(owner, &content, None, palette, dpi, cur);
}

/// The content of the trail chip. The first line is the direction sequence (arrows), the second
/// line the name of the assigned command.
fn tip_content(gesture: &Gesture, tree: bool) -> InfoTipContent {
    let command = gesture_command_for(gesture, tree)
        .and_then(command_label)
        .unwrap_or_else(|| crate::fl!("gesture-tip-unassigned"));
    InfoTipContent {
        name: gesture.to_string(),
        details: vec![(crate::fl!("gesture-tip-command"), command)],
    }
}

/// Of the commands assigned to `gesture`, the one that applies in this view (tree or list).
///
/// As with `[keybindings]`, a list-only ([`Scope::List`]) command is not looked up in the tree, and
/// a tree-only one is not looked up in the list (to match the key operation, where "a list-only
/// operation does nothing in the tree").
fn gesture_command_for(gesture: &Gesture, tree: bool) -> Option<usize> {
    binding::gesture_command(gesture).filter(|&id| applies_in(id, tree))
}

/// Whether the command `id` applies in this view. An id not in the registry (the named band of
/// user-defined commands) always applies.
fn applies_in(id: usize, tree: bool) -> bool {
    match command_registry::by_id(id).map(|c| c.scope) {
        Some(Scope::List) => !tree,
        Some(Scope::Tree) => tree,
        _ => true,
    }
}

/// The display name of a command id. The named band of user-defined commands (#1344) shows the
/// alias as it is.
fn command_label(id: usize) -> Option<String> {
    if let Some(alias) = binding::user_command_alias(id) {
        return Some(alias);
    }
    command_registry::by_id(id).map(|c| crate::infrastructure::i18n::tr(c.name_key))
}

/// If tracking at `WM_RBUTTONUP`, ends it and returns what to do. `None` if not tracking.
///
/// Release the capture **after taking out** the state. `ReleaseCapture` calls `WM_CAPTURECHANGED`
/// synchronously, so releasing first would run its discard first, and the state read here would
/// already be gone.
pub(super) fn finish(hwnd: HWND) -> Option<Release> {
    let pending = unsafe { state_mut(hwnd) }.and_then(|s| s.gesture.take())?;
    unsafe {
        let _ = ReleaseCapture();
    }
    let tree = match unsafe { state_mut(hwnd) } {
        Some(state) => {
            state.info_tip.hide();
            state.mode == ViewMode::Tree
        }
        None => false,
    };
    Some(classify(&pending, |g| gesture_command_for(g, tree)))
}

/// Discards the tracking when the capture is lost, etc. Hides the trail chip only if it was being
/// tracked.
pub(super) fn cancel(state: &mut ViewState) {
    if state.gesture.take().is_some() {
        state.info_tip.hide();
    }
}

/// Runs the assigned command.
///
/// **Post it** (`PostMessageW`). Right now we are inside the view's `wnd_proc` and do not hold the
/// main window's `WindowState`, but the command replaces this view's own model by swapping the list
/// (back, up). Sending it synchronously would rewrite the view state in the middle of this
/// `WM_RBUTTONUP` handling.
///
/// **An id of the named band (user-defined commands, #1344) is resolved to the alias before
/// posting.** The id of the band is the slot number per version of the effective table, and if the
/// table is rebuilt by OK in the settings between the post and the receipt, the same number can
/// point to a different alias (#1409. PR#2370 review P2). A key press is resolved synchronously, so
/// the id can stay as it is; this is the only place that defers it.
pub(super) fn run_command(hwnd: HWND, id: usize) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    match posted_form(id, binding::user_command_alias) {
        Posted::Alias(alias) => {
            post_app_message(root, AppMessage::RunUserCommandAlias { alias });
        }
        Posted::Command(id) => unsafe {
            let _ = PostMessageW(Some(root), WM_COMMAND, WPARAM(id), LPARAM(0));
        },
    }
}

/// The form to post (the decision part of [`run_command`]).
#[derive(Debug, PartialEq, Eq)]
enum Posted {
    /// The alias into which an id of the named band was resolved with the table at the time of the
    /// post.
    Alias(String),
    Command(usize),
}

/// An id of the named band is resolved to the alias with the current table; anything else is
/// carried as the id.
fn posted_form(id: usize, alias_of: impl Fn(usize) -> Option<String>) -> Posted {
    match alias_of(id) {
        Some(alias) => Posted::Alias(alias),
        None => Posted::Command(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An id of the named band is resolved to the alias before posting (#1409 / PR#2370 review P2).
    ///
    /// It fails when the id of the band is put into the post as it is — if the table is rebuilt
    /// before receipt, the same slot points to a different alias and a different external process
    /// is launched.
    #[test]
    fn alias_band_ids_travel_as_aliases() {
        use crate::presentation::components::menu;

        let lookup =
            |id: usize| (id == menu::USER_ALIAS_CMD_FIRST + 1).then(|| "tool-b".to_string());
        assert_eq!(
            posted_form(menu::USER_ALIAS_CMD_FIRST + 1, lookup),
            Posted::Alias("tool-b".into())
        );
        assert_eq!(
            posted_form(menu::IDM_NAV_BACK, lookup),
            Posted::Command(menu::IDM_NAV_BACK)
        );
    }

    fn pending(moves: &[(i32, i32)], grabbed: Option<usize>) -> Pending {
        let mut tracker = GestureTracker::new((0, 0), 24);
        for &pt in moves {
            tracker.feed(pt);
        }
        Pending {
            tracker,
            start: POINT { x: 0, y: 0 },
            grabbed,
        }
    }

    #[test]
    fn press_on_row_defaults_to_right_drag() {
        // By default (on_items = "drag"), a press on a row is a right drag. It is not taken away
        // even if gestures are enabled.
        assert_eq!(route_press(true, true, false), Press::RightDrag);
        assert_eq!(route_press(true, false, false), Press::RightDrag);
        // With no assignment at all, it stays a right drag even with on_items = "gesture".
        assert_eq!(route_press(true, false, true), Press::RightDrag);
        assert_eq!(route_press(true, true, true), Press::Gesture);
    }

    #[test]
    fn press_on_blank_follows_enabled() {
        assert_eq!(route_press(false, true, false), Press::Gesture);
        assert_eq!(route_press(false, true, true), Press::Gesture);
        assert_eq!(route_press(false, false, false), Press::Plain);
    }

    #[test]
    fn list_only_command_does_not_apply_in_tree() {
        let list_only = command_registry::COMMANDS
            .iter()
            .find(|c| c.scope == Scope::List)
            .expect("there is no list-only command at all");
        assert!(applies_in(list_only.id, false));
        assert!(!applies_in(list_only.id, true));
        // The named band (an id not in the registry) applies in both.
        let alias = crate::presentation::components::menu::USER_ALIAS_CMD_FIRST;
        assert!(applies_in(alias, true));
    }

    #[test]
    fn release_without_stroke_is_a_click_at_press_point() {
        // Released after moves below the threshold only: treated as a right click whether or not a
        // command exists.
        let p = pending(&[(10, 5)], Some(3));
        assert_eq!(
            classify(&p, |_| Some(42)),
            Release::Click {
                start: POINT { x: 0, y: 0 },
                grabbed: Some(3),
            }
        );
    }

    #[test]
    fn release_with_assigned_gesture_runs_command() {
        let p = pending(&[(-30, 0)], None);
        let left = Gesture::parse("L").unwrap();
        assert_eq!(
            classify(&p, |g| (*g == left).then_some(7)),
            Release::Command(7)
        );
    }

    #[test]
    fn release_with_unassigned_gesture_does_nothing() {
        // If even one stroke was established, it does not fall back to the menu (so no menu appears
        // when the user thinks they gave up the gesture).
        let p = pending(&[(0, 30)], None);
        assert_eq!(classify(&p, |_| None), Release::Unassigned);
    }
}
