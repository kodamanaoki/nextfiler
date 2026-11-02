//! Verifies that, on the writing side, a dialog's controls are prevented from dropping out of the
//! Tab cycle (#1682).
//!
//! #1665 (OK / Cancel of the shared helper) and #1682 (25 places that do not use the helper) were
//! the same accident — the convention was to write `WS_TABSTOP` by hand as part of `.style()`, so
//! forgetting to write it passed silently. Also, counting "an interactive control without
//! `WS_TABSTOP` in its chain" by machine is not usable either. It could not pick up the form that
//! builds the style into a variable and then passes it as `.style(edit_style)`
//! (`sftp_connect_dialog.rs` and others), and counted as false positives those that **do have it on
//! the variable side**.
//!
//! So `ControlBuilder` now sets `WS_TABSTOP` **automatically from the class**, and only when
//! removing it does one write `.no_tab_stop(reason)`. What is constrained here is that premise —
//! that no back door is open that writes the bits the builder owns back into `.style()` /
//! `.ex_style()` (`the_style_bag_no_longer_carries_builder_owned_bits`), and that the class is
//! passed in a form the builder can judge (`every_class_is_one_the_builder_can_judge`). It does not
//! name places, so it applies as is to dialogs added next.
//!
//! The `WS_EX_CONTROLPARENT` of #1681 (the declaration of a container that hosts children) is on
//! the same table — that one was not even a "forgot to set it"; it was the form where **the
//! children have `WS_TABSTOP` but the parent blocks the route to them**.
//!
//! The `WS_GROUP` of #1697 (the boundary of a group of arrow keys) is also on the same table. The
//! accident there was **forgetting to close**: without a boundary the group extended across the
//! container, and from the end of a settings panel the down arrow escaped to OK / Cancel / the
//! category tree. If the closing position is decided by hand one place at a time, the same
//! judgment is needed every time a panel is added — make the default "close", and only those that
//! continue write `.group_member(reason)`.
//!
//! Whether "the bit that was set actually lands on the window" is measured with a real `HWND` by
//! the unit tests of `src/presentation/dialogs/control_builder.rs`.

use std::fs;
use std::path::{Path, PathBuf};

/// The check target. All calls of `ControlBuilder` are under this.
const DIALOGS_DIR: &str = "src/presentation/dialogs";

/// The only place where the bits the builder owns may be written (the implementation of the
/// setting itself).
const STYLE_BIT_OWNER: &str = "control_builder.rs";

/// The style bits that must not be written outside `ControlBuilder`, and the way to write it
/// instead.
///
/// Only those that **can no longer be told apart once they get mixed into the style bag** are
/// listed. The builder takes care of them through a declarative API, so the caller need not know
/// the bits.
const BUILDER_OWNED_BITS: [(&str, &str); 3] = [
    (
        "WS_TABSTOP",
        "set automatically from the class. Write `.no_tab_stop(reason)` only when removing it from the cycle (#1682)",
    ),
    (
        "WS_EX_CONTROLPARENT",
        "declare a container that hosts child controls with `.hosts_controls()` (#1681)",
    ),
    (
        "WS_GROUP",
        "set by default and closes the group. Write `.group_member(reason)` only when continuing the previous group (#1697)",
    ),
];

/// The function that is always passed through when building a right-aligned button row. Used as
/// **evidence that a row was built**.
const BUTTON_ROW_MARKER: &str = "calc_right_aligned_buttons";

/// What the 2nd and later buttons of a button row must declare. The shared helper declares it
/// itself, so a file that calls it need not write it.
const BUTTON_ROW_DECLARATIONS: [&str; 2] = ["GroupMember::Button", "create_ok_cancel_buttons"];

/// Dialogs that line up buttons by computing the x coordinates themselves, without using
/// [`BUTTON_ROW_MARKER`].
///
/// They cannot be picked up by the marker, so they are guarded by name. **This list falls to the
/// side of "missing things"** (if someone who builds a new hand-assembled row forgets to add it,
/// it goes unchecked), so [`a_row_of_buttons_declares_which_ones_continue_the_group`] also checks
/// the lower bound of "the number of files picked up by the marker", so that the death of the scan
/// itself can be noticed.
///
/// Rows of uneven width (the "Open Repository" + "Close" of `about_dialog`) and those that line up
/// small buttons side by side separately from the main row (`tag_manage_dialog`) go here.
const MANUAL_BUTTON_ROWS: [&str; 3] = [
    "about_dialog.rs",
    "registered_folder_dialog.rs",
    "tag_manage_dialog.rs",
];

/// The lower bound of the number of files that can be judged to have a row by
/// [`BUTTON_ROW_MARKER`] (measured: 25).
///
/// A positive control. Even if the line-boundary computation of `only_in_comment` breaks and every
/// file falls to "no row", `offenders.is_empty()` alone would pass green (#1411 introduced a
/// change that **narrows** what this check picks up, so this is placed as a safety net for the
/// next time it is touched).
const MIN_DETECTED_BUTTON_ROWS: usize = 20;

/// The values that may be passed to `.class()`. The builder decides by **class name** whether a
/// control takes part in the cycle, so if a form not listed here (passed through a variable, etc.)
/// appears, the judgment stops working. When adding to it, review `TAB_STOP_CLASSES` in
/// `control_builder.rs` together.
const KNOWN_CLASSES: [&str; 10] = [
    "w!(\"BUTTON\")",
    "w!(\"EDIT\")",
    "w!(\"COMBOBOX\")",
    "w!(\"LISTBOX\")",
    "w!(\"STATIC\")",
    "w!(\"msctls_progress32\")",
    "WC_LISTVIEWW",
    "WC_TREEVIEWW",
    "UPDOWN_CLASS",
    "HOTKEY_CLASSW",
];

fn dialogs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(DIALOGS_DIR)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("cannot read the dialogs directory") {
        let path = entry.expect("cannot read the directory entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn dialog_sources() -> Vec<(String, String)> {
    let dir = dialogs_dir();
    let mut files = Vec::new();
    collect_rs_files(&dir, &mut files);
    assert!(
        files.len() > 30,
        "only {} dialog sources were found. The path of the check target is off",
        files.len()
    );
    files
        .into_iter()
        .map(|p| {
            let name = p
                .strip_prefix(&dir)
                .expect("not under the target directory")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).expect("cannot read the source");
            (name, text)
        })
        .collect()
}

/// The production-code part with the test modules cut off. Tests that build a verification window
/// with a plain `CreateWindowExW` have to write `WS_TABSTOP` themselves, so they are excluded.
///
/// So as not to cut at a `#[cfg(test)]` attached to a function, only one followed by `mod` is
/// taken as the boundary. `pub mod` is treated the same — that is the form used when handing out
/// scaffolding for verification to other tests (`test_support` in `settings_dialog/panel.rs`).
fn production_part(text: &str) -> Vec<&str> {
    let all: Vec<&str> = text.lines().collect();
    let is_test_mod = |line: &str| {
        let t = line.trim_start();
        t.starts_with("mod ") || t.starts_with("pub mod ")
    };
    let cut = all
        .windows(2)
        .position(|w| w[0].trim_start().starts_with("#[cfg(test)]") && is_test_mod(w[1]));
    match cut {
        Some(i) => all[..i].to_vec(),
        None => all,
    }
}

/// Whether that position of the line is inside a comment. Mentions in documentation are not
/// forbidden.
fn only_in_comment(line: &str, needle_at: usize) -> bool {
    line.find("//").is_some_and(|c| c < needle_at)
}

/// If the bits the builder owns can be written back into the style, it returns to the original
/// state, hidden in a variable and indistinguishable. Since it works even when doubled with the
/// automatic setting, there is no chance to notice.
#[test]
fn the_style_bag_no_longer_carries_builder_owned_bits() {
    let mut offenders = Vec::new();

    for (name, text) in dialog_sources() {
        if name == STYLE_BIT_OWNER {
            continue;
        }
        for (i, line) in production_part(&text).into_iter().enumerate() {
            for (bit, instead) in BUILDER_OWNED_BITS {
                let Some(at) = line.find(bit) else {
                    continue;
                };
                if only_in_comment(line, at) {
                    continue;
                }
                offenders.push(format!("{name}:{}: {} — {instead}", i + 1, line.trim()));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "the caller writes style bits that `ControlBuilder` owns:\n{}",
        offenders.join("\n")
    );
}

/// The builder's automatic setting is decided by looking at the class name. If a class is passed
/// in a form it cannot judge, an interactive control silently drops out of the cycle
/// (`takes_tab_stop` returns `false`).
#[test]
fn every_class_is_one_the_builder_can_judge() {
    let mut unknown = Vec::new();

    for (name, text) in dialog_sources() {
        for (i, line) in production_part(&text).into_iter().enumerate() {
            let Some(at) = line.find(".class(") else {
                continue;
            };
            if only_in_comment(line, at) {
                continue;
            }
            let rest = &line[at + ".class(".len()..];
            let Some(end) = matching_paren(rest) else {
                unknown.push(format!("{name}:{}: cannot pair the parentheses", i + 1));
                continue;
            };
            let arg = rest[..end].trim().trim_start_matches("windows::core::");
            if !KNOWN_CLASSES.contains(&arg) {
                unknown.push(format!("{name}:{}: {arg}", i + 1));
            }
        }
    }

    assert!(
        unknown.is_empty(),
        "a value the builder does not know is passed to `.class()`. Update `TAB_STOP_CLASSES` in \
         `control_builder.rs` and `KNOWN_CLASSES` in this test:\n{}",
        unknown.join("\n")
    );
}

/// A dialog that lines up 2 or more buttons declares that the 2nd and later ones belong to the
/// same group (#1697).
///
/// Making `WS_GROUP` the default affects **every control**, so without the declaration each button
/// of the row becomes a group of one element, and **the arrow keys can no longer move to the
/// neighboring button** (a departure from Win32 convention). The counting uses the **count
/// argument** of `calc_right_aligned_buttons` — it is the only function that places a row
/// right-aligned, so "files that built a row" can be picked up without naming places.
///
/// A row that computes the x coordinates itself without using this function (one of uneven width
/// such as `about_dialog`) cannot be picked up by the marker, so it is lined up by name in
/// [`MANUAL_BUTTON_ROWS`] and required to make the same declaration.
///
/// **A mention in documentation is not a row** (#1411). The doc comment of `BUTTON_W` names this
/// function and says "do not hold the width in 2 places", and the spelling appears there too. At
/// that position `button_count_arg` cannot extract the count and falls to `None` (= not 1), so
/// **even a dialog with only 1 button was mistaken for having a row**. It is passed through
/// [`only_in_comment`] like the other 2 checks — what is dropped is only the spelling inside
/// comments, so every actual call is still looked at as before.
///
/// However, with this exclusion `about_dialog` dropped out of the set of "files that have a row".
/// It used to be **picked up by accident from the mention in a doc comment alone** (deleting
/// `GroupMember::Button` turned it red), so the named list replaces that accident with intent. So
/// that the death of the scan itself can be noticed, the lower bound of the number of files picked
/// up ([`MIN_DETECTED_BUTTON_ROWS`]) is also checked.
#[test]
fn a_row_of_buttons_declares_which_ones_continue_the_group() {
    let mut offenders = Vec::new();
    let mut detected = 0usize;
    let mut seen_manual = Vec::new();

    for (name, text) in dialog_sources() {
        if name == "dialog_helper.rs" {
            continue; // The function that builds the row itself (the caller decides the count)
        }
        let production = production_part(&text).join("\n");
        let has_marker_row = production.match_indices(BUTTON_ROW_MARKER).any(|(at, _)| {
            let line_start = production[..at].rfind('\n').map_or(0, |n| n + 1);
            let line_end = production[at..]
                .find('\n')
                .map_or(production.len(), |n| at + n);
            if only_in_comment(&production[line_start..line_end], at - line_start) {
                return false;
            }
            button_count_arg(&production[at..]).is_none_or(|count| count != "1")
        });
        if has_marker_row {
            detected += 1;
        }
        let is_manual = MANUAL_BUTTON_ROWS.contains(&name.as_str());
        if is_manual {
            seen_manual.push(name.clone());
        }
        if !has_marker_row && !is_manual {
            continue;
        }
        if BUTTON_ROW_DECLARATIONS
            .iter()
            .any(|d| production.contains(d))
        {
            continue;
        }
        offenders.push(name);
    }

    assert!(
        offenders.is_empty(),
        "2 or more buttons are lined up, but the `.group_member(GroupMember::Button)` of the 2nd \
         and later ones is not written (the arrow keys can no longer move to the neighboring \
         button. #1697):\n{}",
        offenders.join("\n")
    );
    // The named list points to files that really exist. If a rename or move knocks the spelling
    // out, that file silently goes unchecked.
    seen_manual.sort();
    let mut expected: Vec<String> = MANUAL_BUTTON_ROWS.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        seen_manual, expected,
        "`MANUAL_BUTTON_ROWS` points to a file that does not exist (left behind by a rename or move)"
    );
    // A positive control. Even if the scan breaks and every file falls to "no row", the assert
    // above stays green.
    assert!(
        detected >= MIN_DETECTED_BUTTON_ROWS,
        "only {detected} files were judged to have a row by the marker (minimum \
         {MIN_DETECTED_BUTTON_ROWS}). The scan may be broken and seeing nothing"
    );
}

/// Returns the 2nd argument of `calc_right_aligned_buttons(...)` (the number of buttons).
///
/// The arguments themselves contain parentheses and commas, as in `s(DIALOG_WIDTH, dpi)`, so it
/// **counts the nesting** and splits only at top-level commas (cutting at the first `)` would cut
/// in the middle of the width argument).
fn button_count_arg(from_marker: &str) -> Option<&str> {
    let open = from_marker.find('(')?;
    let args = &from_marker[open + 1..];
    let end = matching_paren(args)?;
    let args = &args[..end];

    let mut depth = 0usize;
    let mut parts = Vec::new();
    let mut start = 0usize;
    for (i, c) in args.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(args[start..].trim());
    parts.get(1).copied()
}

/// Counting from just after `.class(`, returns the position of the matching `)`.
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}
