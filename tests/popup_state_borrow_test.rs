//! Pins down, on the writing side, that no exclusive reference to `WindowState` is held across the
//! modal loop of a pop-up (#1725).
//!
//! A pop-up (`MenuBuilder::show_popup`) is a modal loop that **does not return until it closes**,
//! and both the `pump` of the own-drawn pop-up (#853) and the standard `TrackPopupMenu`
//! `DispatchMessageW` any message they do not consume themselves. So while the menu is showing, a
//! normal `AppMessage` re-enters main's `wnd_proc`, and **another `&mut WindowState`** is created
//! from `GWLP_USERDATA`. If the caller keeps holding its `&mut`, the exclusive references overlap
//! (undefined behavior in Rust).
//!
//! The review P2 of #1714 (PR#1724) fixed just one spot, but **fixing the inside of a function does
//! not close the hole if the caller holds the borrow** — the borrow spans the whole chain of calls.
//! So this file pins down two things:
//!
//! 1. Only [`POPUP_OWNER`] may write `.show_popup(` (`popup_host` is the one merge point).
//! 2. **In the transitive closure of callers traced back from the functions that open a pop-up**,
//!    no function takes `WindowState` by reference. A check that looks only one level up lets the
//!    very accident of this case through (`show_encoding_menu` takes no `&mut`, but `open_menu`
//!    holds one).
//!
//! The scan itself lives in [`common::fn_scan`]. The same kind of check also exists in
//! `tests/self_send_reentrancy_test.rs` (a synchronous `SendMessageW` to the own window, #1896);
//! if it were duplicated, fixing only one copy would silently loosen the other.
//!
//! # Where the closure ends, and the hole that was open there
//!
//! The trace back stops at a function that takes `*mut WindowState`. The dispatch functions of
//! `wnd_proc` (`input::handle` / `app_messages::handle`) are such functions, and **the borrow is
//! created per arm and closed inside the arm** — they have no borrow in their arguments, so there
//! is no point tracing further up.
//!
//! That holds only if "it is created per arm", though: **if one borrow is created before the
//! `match msg` and then dispatched, the borrow stays alive even in the arm that opens a pop-up**
//! (review P2 of PR#1732. `input::handle` actually had that shape, and removing `state` from the
//! arguments alone did not close it). Since the trace back stops there, this shape can only be
//! checked directly here (`the_message_dispatchers_borrow_per_arm`).
//!
//! A check of the same kind that pins down "the writing side" is `tests/dialog_tabstop_test.rs`
//! (#1682 / #1681 / #1697). It names no place, so it applies as is to the next menu that is added.
//!
//! # The cursor convention is a property of the same merge point (#1741)
//!
//! Relying on `show_popup` being the only entrance (1. above), this file also pins down that
//! **the cursor is reset to the arrow just before opening** (`the_popup_funnel_resets_the_cursor`).
//! Without this, the menu inherits the shape from just before it opens: the drop menu of a
//! right-button drag keeps the OLE "move" cursor, and the column header menu opened on a column
//! border keeps the column-resize cursor. **The class cursor of the pop-up cannot take over** —
//! measurement (#1741) showed that while the capture is on the pop-up, `WM_SETCURSOR` never
//! arrives, so `DefWindowProc` never gets a chance to pick the class cursor.

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{
    all_functions, code_part, production_part, sources, state_borrowers_reaching,
};

/// The only place that may call `MenuBuilder::show_popup` (the implementation of the merge point
/// itself).
const POPUP_OWNER: &str = "windows/window_state/popup_host.rs";

/// The calls of the merge point that opens a pop-up. A function containing one of them is an origin
/// of the transitive closure.
const POPUP_ENTRIES: [&str; 2] = ["popup_host::open(", "popup_host::with_state("];

/// The only entrance that both the own-drawn pop-up and the standard `TrackPopupMenu` go through
/// (the home of the cursor convention of #1741).
const POPUP_FUNNEL: &str = "components/menu_builder.rs";

/// The function that resets the cursor to the arrow just before opening (#1741).
const CURSOR_RESET: &str = "reset_cursor_to_arrow(";

/// If a menu could be opened directly, bypassing the merge point, the other half of this check (the
/// transitive closure of the borrow) would lose its origins. The visibility of `show_popup` is
/// `pub(crate)`, so the type cannot stop it.
#[test]
fn only_the_popup_host_opens_menus() {
    let mut offenders = Vec::new();

    for (name, text) in sources() {
        if name == POPUP_OWNER {
            continue;
        }
        for (i, line) in production_part(&text).into_iter().enumerate() {
            if code_part(line).contains(".show_popup(") {
                offenders.push(format!("{name}:{}: {}", i + 1, line.trim()));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "`show_popup` is called directly. Go through `popup_host::open` / \
         `popup_host::with_state` for a pop-up (no exclusive reference to `WindowState` may \
         stay alive during the modal loop, #1725):\n{}",
        offenders.join("\n")
    );
}

/// The merge point resets the cursor to the arrow before it shows the menu (#1741).
///
/// `only_the_popup_host_opens_menus` guarantees that "nothing but `show_popup` can open one", so
/// **looking at this one place covers every menu**. The order is checked too — `TrackPopupMenu` /
/// `popup_menu::track` both do not return until they close, so a reset placed after them runs only
/// once the menu has closed.
#[test]
fn the_popup_funnel_resets_the_cursor() {
    let funcs = all_functions();
    let funnel = funcs
        .iter()
        .find(|f| f.name == "show_popup" && f.file == POPUP_FUNNEL)
        .expect("`show_popup` not found. The scan is broken");

    let reset = funnel.body.find(CURSOR_RESET).unwrap_or_else(|| {
        panic!(
            "`show_popup` does not call `{CURSOR_RESET}`. The menu inherits the cursor shape from \
             just before it opens, so the drop menu of a right drag comes up with the \"move\" \
             cursor (#1741)"
        )
    });
    let opens = ["popup_menu::track(", "TrackPopupMenu("]
        .iter()
        .filter_map(|p| funnel.body.find(p))
        .min()
        .expect("`show_popup` does not show the menu. The scan is broken");
    assert!(
        reset < opens,
        "The cursor reset is placed after the menu is shown. Neither loop returns until it closes, \
         so the previous shape stays for the whole time it is showing (#1741)"
    );

    // The reset itself has not lost its content (if `SetCursor` were removed, only the call would
    // remain).
    let helper = funcs
        .iter()
        .find(|f| f.name == "reset_cursor_to_arrow" && f.file == POPUP_FUNNEL)
        .expect("`reset_cursor_to_arrow` not found");
    for needle in ["SetCursor(", "IDC_ARROW"] {
        assert!(
            helper.body.contains(needle),
            "`reset_cursor_to_arrow` does not use `{needle}` (#1741)"
        );
    }
}

/// The dispatch functions of `wnd_proc` create the borrow **per arm** (review P2 of PR#1732).
///
/// `nothing_holds_window_state_across_a_popup` stops its trace back at a function that takes
/// `*mut WindowState` — because it rests on the premise that "no borrow in the arguments = it is
/// created and closed inside the arm". What breaks that premise is **the shape that creates one
/// borrow before the `match msg` and then dispatches**: then the borrow stays alive in every arm,
/// and the exclusive references overlap in the arm that opens a pop-up. Removing `state` from the
/// arguments does not close it, and `input::handle` actually remained in this shape.
#[test]
fn the_message_dispatchers_borrow_per_arm() {
    let offenders: Vec<String> = all_functions()
        .into_iter()
        .filter(|f| f.signature.contains("*mut WindowState"))
        .filter_map(|f| {
            // Only a function with a `match msg` is a dispatch function. One without it (such as
            // `handle_wm_destroy`) is a single piece of processing as a whole, so it may borrow at
            // the top.
            let at = f.body.find("match msg")?;
            f.body[..at]
                .contains("&mut *")
                .then(|| format!("{}: {}", f.file, f.signature.trim()))
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "A dispatch function of `wnd_proc` borrows `WindowState` before the `match msg`. The \
         borrow stays alive even in the arm that opens a pop-up, and overlaps the `&mut \
         WindowState` that the re-entered `wnd_proc` creates from the same pointer (#1725). \
         Create `&mut *state_ptr` only inside the arm that uses it:\n{}",
        offenders.join("\n")
    );
}

/// No function on a route that opens a pop-up takes `WindowState` by borrow.
///
/// **One level is not enough** — the core of #1725 was the shape in which "the function that builds
/// the menu takes no `&mut`, but its caller kept holding one". This traces the calls back to build
/// the closure and checks that none of them has a borrow in its arguments.
#[test]
fn nothing_holds_window_state_across_a_popup() {
    let funcs = all_functions();

    // Origins: the functions that call the merge point (excluding the implementation of the merge
    // point itself).
    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.file != POPUP_OWNER && POPUP_ENTRIES.iter().any(|e| f.body.contains(e)))
        .map(|(i, _)| i)
        .collect();
    let offenders: Vec<String> =
        state_borrowers_reaching(&funcs, seeds, 8, "a function that opens a pop-up")
            .into_iter()
            .map(|i| format!("{}: {}", funcs[i].file, funcs[i].signature.trim()))
            .collect();

    assert!(
        offenders.is_empty(),
        "A function on a route that opens a pop-up takes `WindowState` by borrow. `wnd_proc` \
         borrows the same `WindowState` again in the middle of the modal loop, so the exclusive \
         references overlap (#1725). Take an `HWND` and split the work into \"before opening / \
         during the menu / after closing\" with `popup_host::with_state`:\n{}",
        offenders.join("\n")
    );
}
