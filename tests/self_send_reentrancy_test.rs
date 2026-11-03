//! Restricts, on the side of how code is written, that a synchronous message is not sent to the
//! own window while `WindowState` is borrowed, re-entering `wnd_proc` (#1896).
//!
//! The main window's `wnd_proc` builds `&mut WindowState` from `GWLP_USERDATA`. Therefore, **if
//! the side holding a borrow sends `SendMessageW` to its own window, two exclusive references to
//! the same object are alive during the send** (undefined behavior in Rust). It is a synchronous
//! send, so unlike `PostMessageW` it also does not "arrive after the caller's borrow has closed".
//!
//! What #1725 (`tests/popup_state_borrow_test.rs`) blocked was another kind of the same family —
//! the form where a pop-up's modal loop re-enters via `DispatchMessageW`. This one is **sent
//! explicitly from our side without going through a pop-up**, so the route is shorter and harder
//! to find. In fact there were 4 places as of #1896, and one of them was a **copy** whose comment
//! said "match the pattern of `view_mode.rs`".
//!
//! # What it forbids
//!
//! The synchronous send of [`REENTRANT_MESSAGES`]. The only places that handle these two are the
//! final `match` of `main_window.rs` and one arm of `main_window/layout.rs`, and **both arms build
//! `&mut *state_ptr`**. Instead of sending, calling the receiving body directly
//! (`CommandHandler::handle` / `LayoutController::apply_size`) only requires passing the `&mut`
//! the caller already holds, and the execution order does not change either (neither arm falls
//! through to `DefWindowProc`). The `WM_APPCOMMAND` arm of `input.rs` had this form from the start.
//!
//! # Looking one level is not enough
//!
//! The send itself may be folded into a helper, and that helper receives only an `HWND`. The one
//! holding the borrow is **the caller of that helper**, so as in #1725 this looks at **the
//! transitive closure traced backward through calls**. In fact `popup_host::forward_as_command`
//! (the merge point of #1725) and `toolbar::perform` / `drive_bar::notify_parent`, where a child
//! window passes `WM_COMMAND` to its parent, have this shape. All of them are called outside a
//! borrow, so they pass, but that is **something that can be said only after looking at the
//! closure**, and it cannot be confirmed in the form of "name the file and exclude it".
//!
//! The scan shares [`common::fn_scan`] with `tests/popup_state_borrow_test.rs`.

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{Func, all_functions, state_borrowers_reaching};

/// Messages whose receiving arm builds `&mut WindowState`.
const REENTRANT_MESSAGES: [&str; 2] = ["WM_COMMAND", "WM_SIZE"];

/// Extracts the argument list of a `SendMessageW(` call up to the matching `)` (across newlines).
///
/// It counts the parentheses inside the arguments (`Some(WPARAM(0))` etc.), so when only the
/// second argument of `SendMessageW(hwnd, WM_SIZE, …)` is wanted, it does not swallow the next
/// call.
fn send_message_args(text: &str) -> Vec<String> {
    const NEEDLE: &str = "SendMessageW(";
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find(NEEDLE) {
        let open = at + found + NEEDLE.len();
        let mut i = text[..open].chars().count();
        let mut depth = 1usize;
        let mut args = String::new();
        while i < chars.len() {
            match chars[i] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            args.push(chars[i]);
            i += 1;
        }
        out.push(args);
        at = open;
    }
    out
}

/// If the body of this function synchronously sends a re-entrant message, the name of that
/// message.
fn sends_reentrant_message(f: &Func) -> Option<&'static str> {
    send_message_args(&f.body).into_iter().find_map(|args| {
        REENTRANT_MESSAGES
            .iter()
            .find(|m| args.contains(*m))
            .copied()
    })
}

/// The scanner can resolve **calls with a fully qualified path**.
///
/// This pins a miss found by the mutation check of #1896. Even when `dispatch` was mutated into
/// calling `crate::presentation::windows::window_state::popup_host::forward_as_command(…)`, the
/// scanner skipped the whole identifier following `::`, so the closure did not grow and **the
/// check below stayed green**. If this loosens, both
/// `nothing_holds_window_state_across_a_self_send` and the transitive closure of
/// `tests/popup_state_borrow_test.rs` stop working without turning red.
#[test]
fn the_scanner_resolves_fully_qualified_calls() {
    let f = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "caller".to_string(),
        signature: " fn caller(window: HWND) {".to_string(),
        body: "\
crate::presentation::windows::window_state::popup_host::forward_as_command(window, id);
Self::apply_size(state, window, w, h);
LayoutController::relayout(state, window);
bare_helper(window);
"
        .to_string(),
    };
    let calls = f.calls();
    let has = |q: Option<&str>, n: &str| calls.iter().any(|(cq, cn)| cq.as_deref() == q && cn == n);

    assert!(
        has(Some("popup_host"), "forward_as_command"),
        "a call with a fully qualified path is not picked up. The qualifier is resolved by the \
         last segment (`popup_host`): {calls:?}"
    );
    assert!(has(Some("Self"), "apply_size"), "`Self::` is not picked up");
    assert!(
        has(Some("LayoutController"), "relayout"),
        "`Type::` is not picked up"
    );
    assert!(
        has(None, "bare_helper"),
        "a call without a qualifier is not picked up"
    );
    assert!(
        !has(None, "forward_as_command"),
        "a qualified call is also counted as unqualified; it wrongly hits a free function of the \
         same name"
    );
}

/// A function on a route that synchronously sends a re-entrant message does not receive
/// `WindowState` by borrow.
///
/// It does not name locations, so it also works when the next person who wants to "recompute the
/// layout" or "merge into a command" copies the same form — the 4 places of #1896 grew that way.
#[test]
fn nothing_holds_window_state_across_a_self_send() {
    let funcs = all_functions();

    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| sends_reentrant_message(f).is_some())
        .map(|(i, _)| i)
        .collect();
    let offenders: Vec<String> =
        state_borrowers_reaching(&funcs, seeds, 5, "a function sending a re-entrant message")
            .into_iter()
            .map(|i| &funcs[i])
            .map(|f| {
                let via = sends_reentrant_message(f)
                    .map(|m| format!(" (sends {m} directly)"))
                    .unwrap_or_else(|| " (calls a function that sends)".to_string());
                format!("{}: {}{via}", f.file, f.signature.trim())
            })
            .collect();

    assert!(
        offenders.is_empty(),
        "there is a route that synchronously sends `WM_COMMAND` / `WM_SIZE` to the own window \
         while `WindowState` is borrowed. The receiving arm builds `&mut WindowState` from \
         `GWLP_USERDATA`, so two exclusive references are alive during the send (#1896). The \
         caller already holds the borrow, so call the receiving body directly \
         (`CommandHandler::handle` / `LayoutController::apply_size` / \
         `LayoutController::relayout`):\n{}",
        offenders.join("\n")
    );
}
