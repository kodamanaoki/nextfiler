//! Pins down, on the writing side, that no exclusive reference to `WindowState` is held across a
//! modal (#1940, #1942, #1957).
//!
//! Like a pop-up, `DialogHelper::run_modal_loop` calls `DispatchMessageW` on any message it does
//! not consume itself. So while the dialog is showing, a normal `AppMessage` re-enters main's
//! `wnd_proc`, and **another `&mut WindowState`** is created from `GWLP_USERDATA`. Both
//! `dispatch_commands!` and every controller take `&mut WindowState`, so opening a dialog directly
//! inside them makes the exclusive references overlap (undefined behavior in Rust).
//!
//! What #1725 (`tests/popup_state_borrow_test.rs`) closed was a different member of the same
//! family, and all it pinned down was `MenuBuilder::show_popup`. `run_modal_loop` was left out of
//! scope.
//!
//! # Looking one level up is not enough
//!
//! The loop is run by the `show` of each dialog (`src/presentation/dialogs/`), which takes only an
//! `HWND`. The one holding a borrow is **its caller**, so, as in #1725 / #1896, this looks at **the
//! transitive closure of callers traced back**. The scan and the judgment are shared with the other
//! two tests through [`common::fn_scan`].
//!
//! # How the origins are built (four ways are needed)
//!
//! 1. Functions that call `run_modal_loop(` directly — the `show` of each dialog.
//! 2. Functions in which **the name of a type that has a modal loop** appears ([`modal_types`]).
//!    The `.show(` of `let d = T::new(w); d.show(…)` cannot be traced to the receiver's type, and
//!    resolving by name would hit even `toast.show(`. Going by the type name does not misfire. The
//!    2 places in `file_ops_properties.rs` that grep turned up when #1940 was filed but the scan
//!    did not pick up are this case.
//! 3. The arms of `dispatch_commands!` ([`common::fn_scan`] synthesizes them as pseudo functions).
//! 4. **The method names of `DialogService`** ([`service_modal_methods`]).
//!    `state.services.dialog_service.show_xxx(…)` goes through a trait object, so it cannot be
//!    traced to the implementation. From the implementation side (`dialogs/service.rs`), the
//!    "methods that reach a modal loop" are derived mechanically, and the callers are made origins
//!    by those names. They are distinctive names such as `show_create_dir_dialog`, so, unlike 2,
//!    resolving by name does not misfire (#1942).
//!
//! # How to fix
//!
//! Post an `AppMessage` and end the processing of the command there; the receiving side does
//! **not** take `&mut WindowState` as an argument, and splits the borrow into 3 stages from the
//! `hwnd` and a raw pointer (the same shape as `popup_host`):
//!
//! 1. **Before opening** — take out the values it needs **by value** (the borrow closes here).
//! 2. **During the modal** — zero borrows. A re-entered `AppMessage` may be processed normally.
//! 3. **After closing** — **take the borrow again** from `GWLP_USERDATA` and do the rest.
//!
//! The moment `&mut WindowState` is taken as an argument, **the caller stays holding it**, so the
//! hole does not close (the module comment of
//! `src/presentation/windows/window_state/popup_host.rs`).
//!
//! # Where the return value drives the rest of the operation (#1942)
//!
//! The side that was opened through `DialogService` had a different shape from the "when it opens
//! and closes, carry on" of #1940 — the `bool` of the delete confirmation becomes the go/no-go as
//! it is, and the outcome of the batch rename becomes the content of the rename. Switching to
//! posting requires the caller to give up the "wait for the answer" form, so the shape is: **the
//! gatekeeper and the approval decision stay before the post, and only the dialog and its cleanup
//! move to the delivery destination**. If the decision were moved to the destination too, "what was
//! checked before opening" would scatter route by route (the [`DuplicateApproval`] of
//! `confirm_duplicate` is an example of that shape: the place that issues the approval stays one,
//! and only the branch that runs the modal is turned to posting).
//!
//! [`DuplicateApproval`]: ../src/presentation/windows/window_state/file_operation_controller/operations.rs
//!
//! # An OS modal is in the same family (#1957)
//!
//! `MessageBoxW` and `IFileDialog::Show` do not run a loop of their own, but **inside the OS they
//! deliver an already-posted `AppMessage` to the `wnd_proc` of the same thread**, so the way the
//! borrows overlap is the same as with `run_modal_loop`. They were out of scope in #1940 / #1942
//! not because they are harmless but because confirmation dialogs are on nearly every route and the
//! number was an order of magnitude larger; this third test put them among the origins
//! ([`OS_MODAL_ENTRIES`]).
//!
//! There are two ways to fix it:
//!
//! - **Notification** (the return value is not used) — post `AppMessage::NotifyUser`
//!   (`ErrorPresenter::post_notify` / `post_message`). The caller need not wait for the answer, so
//!   the control flow does not change, and the notification appears one message later instead.
//! - **Confirmation** (a `bool` or the like drives the rest) — the same shape as "Where the return
//!   value drives the rest of the operation" above. The gatekeeper and the approval decision stay
//!   before the post.
//!
//! # The shell's own dialogs are in the same family (#3047)
//!
//! The Recycle Bin operations that the shell carries out — the `delete` / `undelete` verbs of
//! `IContextMenu::InvokeCommand` and `SHEmptyRecycleBin` — show the shell's confirmation (or the
//! conflict dialog of a restore) and run **a nested message loop on the calling thread**. Inside
//! it `WM_CLOSE` is processed, and `WM_DESTROY` frees the `WindowState` while the caller still
//! held `&mut` to it: the follow-up wrote to freed memory and the process died with heap
//! corruption (`0xC0000374`). The calls are made in `infrastructure` behind
//! `ShellActionFileSystem`, outside the scanned tree, so the origins are **the trait's method
//! names at the call site** ([`SHELL_DIALOG_METHODS`]). The job-run ones (`restore_all_items`, the
//! Undo of a delete) run on a worker thread and are not among them.
//!
//! Handing an item to the shell to open or edit it is the same (#3073): for a file with the Mark
//! of the Web, `ShellExecuteExW` shows "Open File - Security Warning" and waits in a nested
//! message loop (measured for the default verb and for `edit`). Those names are common (`execute`
//! is also a dialog's own method), so they count only together with `as_shell_actionable` in the
//! same body ([`SHELL_LAUNCH_METHODS`]) — the trait object is always taken out that way. The
//! warning is not even needed (#3082): `ShellExecuteExW` dispatches posted messages on the calling
//! thread with a plain handler too, so the remote edit's direct call of the `edit` verb is an
//! origin by its name ([`SHELL_LAUNCH_FUNCTIONS`]). The *Properties* verb shows nothing modal
//! either and is counted with the launches for the same reason (#3170).

use std::collections::BTreeSet;

mod common;

use common::fn_scan::{Func, all_functions, caller_closure, state_borrowers_reaching};

/// The call that runs a modal loop.
const MODAL_ENTRY: &str = "run_modal_loop(";

/// A modal that the OS side delivers messages for (#1957).
///
/// `MessageBoxW` can be picked up by name. `.Show(` alone for `IFileDialog::Show` would get mixed
/// up with other `show`s, so it also checks that **an interface name appears in the same body**
/// (the shape always binds one of `IFileOpenDialog` / `IFileSaveDialog` / `IFileDialog` before
/// calling `Show`, so nothing slips through).
const OS_MODAL_ENTRIES: [&str; 1] = ["MessageBoxW("];

/// The methods of `ShellActionFileSystem` whose implementation shows the shell's own dialog with a
/// nested message loop on the calling thread (#3047). They are distinctive names called on the
/// trait object, so the call site is picked up by the leading `.` (the job's
/// `request_restore_items(` does not match `.restore_items(`).
const SHELL_DIALOG_METHODS: [&str; 3] = [
    ".delete_recycle_bin_items(",
    ".restore_items(",
    ".empty_recycle_bin(",
];

/// The methods of `ShellActionFileSystem` that can show the shell's security warning for a file
/// with the Mark of the Web (#3073). Picked up only where the body also takes the capability out
/// with [`SHELL_ACTIONABLE`], since `.execute(` alone also hits a dialog's `self.execute(window)`.
///
/// The *Properties* verb shows no warning, but `ShellExecuteExW` dispatches posted messages during
/// it all the same (#3170, measured on 2026-11-21: 1,242 to 23,179 deliveries in a 7 to 67 ms call
/// for a file, a folder, a drive root and the Recycle Bin).
const SHELL_LAUNCH_METHODS: [&str; 3] = [".execute(", ".edit(", ".show_properties("];

/// How the shell capability is taken out of a `FileSystem` (the receiver of
/// [`SHELL_LAUNCH_METHODS`]).
const SHELL_ACTIONABLE: &str = "as_shell_actionable()";

/// The shell's `edit` verb called directly, not through the capability: the launch of a remote
/// edit, which needs the process handle (#3082). `ShellExecuteExW` dispatches posted messages on
/// the calling thread even when it shows nothing (measured with a plain `NOTEPAD.EXE %1`
/// handler). The name is distinctive, so it counts on its own.
const SHELL_LAUNCH_FUNCTIONS: [&str; 1] = ["shell_edit_tracked("];

/// The mark of `IFileDialog::Show`. **Both** `.Show(` and a type name are needed.
const FILE_DIALOG_SHOW: &str = ".Show(";
const FILE_DIALOG_TYPES: [&str; 3] = ["IFileOpenDialog", "IFileSaveDialog", "IFileDialog"];

/// The type that carries the implementation of `run_modal_loop` itself.
///
/// The same type also carries helpers that do not run a modal loop, such as `show_error_message` /
/// `show_login_confirm` (both `MessageBoxW`), so it is **left out of the type-name seeding route**.
/// If it were not, every function that merely calls `DialogHelper::show_error_message` would become
/// an origin.
const MODAL_LOOP_OWNER: &str = "DialogHelper";

/// The lower bound of the origins. Even if the scan breaks and finds 0, the result would be green
/// as "no violations", so it is set below the real number (over 110 since #1957, which added the OS
/// modals) to detect the death.
const MIN_MODAL_ENTRIES: usize = 60;

/// The implementation of `DialogService`. The names of the methods that reach a modal are derived
/// from here mechanically (#1942).
const SERVICE_IMPL_FILE: &str = "dialogs/service.rs";
const SERVICE_IMPL_TY: &str = "WindowsDialogService";

/// The lower bound of the implementation methods of `DialogService`. If the scan loses sight of
/// this `impl`, **the routes through the service vanish entirely** from the origins, so this is set
/// so that 0 does not stay green either (18 as of 2026-08).
const MIN_SERVICE_METHODS: usize = 12;

/// The names of the types that have a modal loop (`SettingsDialog` / `PropertyDialog` …).
fn modal_types(funcs: &[Func]) -> BTreeSet<String> {
    funcs
        .iter()
        .filter(|f| f.ui_body().contains(MODAL_ENTRY))
        .filter_map(|f| f.impl_ty.clone())
        .filter(|t| t != MODAL_LOOP_OWNER)
        .collect()
}

/// Whether this function opens a modal dialog (i.e. is an origin of the transitive closure).
fn opens_modal_dialog(f: &Func, types: &BTreeSet<String>) -> bool {
    let body = f.ui_body();
    body.contains(MODAL_ENTRY) || types.iter().any(|t| body.contains(&format!("{t}::")))
}

/// Whether this function opens an OS modal (`MessageBoxW` / `IFileDialog::Show`) (#1957).
fn opens_os_modal(f: &Func) -> bool {
    let body = f.ui_body();
    OS_MODAL_ENTRIES.iter().any(|e| body.contains(e))
        || (body.contains(FILE_DIALOG_SHOW) && FILE_DIALOG_TYPES.iter().any(|t| body.contains(t)))
}

/// Whether this function calls a shell operation that shows the shell's own dialog (#3047), or
/// hands an item to the shell where the security warning can come up (#3073).
fn opens_shell_dialog(f: &Func) -> bool {
    let body = f.ui_body();
    SHELL_DIALOG_METHODS.iter().any(|m| body.contains(m))
        || SHELL_LAUNCH_FUNCTIONS.iter().any(|m| body.contains(m))
        || (body.contains(SHELL_ACTIONABLE)
            && SHELL_LAUNCH_METHODS.iter().any(|m| body.contains(m)))
}

/// Whether this function opens a modal **in its own body**. It is the basis for deriving the routes
/// through the service.
fn opens_modal_directly(f: &Func, types: &BTreeSet<String>) -> bool {
    opens_modal_dialog(f, types) || opens_os_modal(f) || opens_shell_dialog(f)
}

/// The names of the methods of `DialogService` whose implementation reaches a modal loop.
///
/// # Why pick them up by name
///
/// The caller side is `state.services.dialog_service.show_xxx(…)` — **a method call on a trait
/// object**, so none of the resolution of [`common::fn_scan`] (same file / type name / module name)
/// hits, and it cannot be traced to the implementation (`WindowsDialogService` in
/// `dialogs/service.rs`). So **the names are derived mechanically from the implementation side**,
/// and the callers are made origins.
///
/// Resolving `.show(` by name would hit even `toast.show(` and turn every route into a false
/// positive, but what is picked up here is a distinctive name such as `show_create_dir_dialog`, so
/// it does not misfire.
///
/// # One level is not enough
///
/// The implementation of `show_rename_dialog` only delegates to `self.show_input_dialog(…)`, and
/// the name of a type with a modal loop appears nowhere in it. If a one-level judgment were enough,
/// **this one alone would drop out of the origins** and `handle_rename_path` would pass the check
/// untouched. Run it to a fixed point ([`the_scanner_follows_service_delegation`]).
///
/// The delegation is not traced by hand but passed to [`common::fn_scan::caller_closure`] because
/// **following only the delegation inside the service is not enough** (#1957). The implementation
/// of `show_error_message` only calls `DialogHelper::show_error_message`, and neither
/// `MessageBoxW` nor any other service method appears in its body — a hand-written one-level
/// fixed point could not pick it up, and the routes via `ErrorPresenter::notify` were missing from
/// the origins entirely.
///
/// [`the_scanner_follows_service_delegation`]: the_scanner_follows_service_delegation
fn service_modal_methods(funcs: &[Func], types: &BTreeSet<String>) -> BTreeSet<String> {
    let impls = funcs
        .iter()
        .filter(|f| f.file == SERVICE_IMPL_FILE && f.impl_ty.as_deref() == Some(SERVICE_IMPL_TY));
    assert!(
        impls.clone().count() >= MIN_SERVICE_METHODS,
        "only {} methods of `{SERVICE_IMPL_TY}` found. The scan is broken",
        impls.clone().count()
    );
    let direct: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| opens_modal_directly(f, types))
        .map(|(i, _)| i)
        .collect();
    caller_closure(funcs, direct)
        .into_iter()
        .map(|i| &funcs[i])
        .filter(|f| f.file == SERVICE_IMPL_FILE && f.impl_ty.as_deref() == Some(SERVICE_IMPL_TY))
        .map(|f| f.name.clone())
        .collect()
}

/// Whether this function opens a modal dialog through `DialogService`.
fn opens_modal_via_service(f: &Func, methods: &BTreeSet<String>) -> bool {
    let body = f.ui_body();
    methods.iter().any(|m| body.contains(&format!(".{m}(")))
}

/// Whether this function opens a modal dialog (directly or through the service), i.e. is an origin
/// of the transitive closure.
fn opens_modal(f: &Func, types: &BTreeSet<String>, methods: &BTreeSet<String>) -> bool {
    opens_modal_directly(f, types) || opens_modal_via_service(f, methods)
}

/// The scanner sees the arms of `dispatch_commands!`.
///
/// This macro expands the body for each command id into an arm of the `match` in `pub fn
/// handle(window, state: &mut WindowState, …)`. No `fn` appears in the text, so a naive scan **does
/// not see them at all** — the 3 places in `command_handler/view.rs` that grep turned up when #1940
/// was filed (settings / shortcut list / version info) are this case, and if this loosens, **the
/// whole command handler** drops out of this check, of `tests/popup_state_borrow_test.rs` and of
/// `tests/self_send_reentrancy_test.rs`.
#[test]
fn the_scanner_sees_dispatch_command_arms() {
    let funcs = all_functions();
    let arms: Vec<&Func> = funcs
        .iter()
        .filter(|f| f.name == "handle" && f.file.starts_with("command_handler/"))
        .collect();

    assert!(
        arms.len() >= 5,
        "only {} arms of `dispatch_commands!` found. The synthesis of the macro is broken",
        arms.len()
    );
    assert!(
        arms.iter().all(|f| f.borrows_state()),
        "a synthesized pseudo function does not have `&mut WindowState`. It disagrees with the \
         signature after expansion"
    );
    // The content really is there (the two above pass even with an empty body).
    let view = arms
        .iter()
        .find(|f| f.file == "command_handler/view.rs")
        .expect("`dispatch_commands!` of `view.rs` not found");
    assert!(
        view.body.contains("IDM_VIEW_REFRESH"),
        "the content of the arm was not picked up. The end detection of the macro block is broken"
    );
}

/// The scanner sees functions with a **visibility that contains spaces** (#1957).
///
/// `pub(in crate::presentation::windows::window_state) fn` has spaces in the qualifier, so cutting
/// naively by word does not recognize it as a declaration and **the function vanishes entirely**.
/// Once it vanishes, the chain of calls is cut there, and both upstream and downstream drop out of
/// this check — `submit_transfer_with_policy` is the merge point of transfers (#1916), and although
/// it calls `confirm_transfer` (`MessageBoxW`) while taking `&mut WindowState`, all 3 checks passed
/// it untouched until #1957 noticed.
#[test]
fn the_scanner_sees_restricted_visibility_fns() {
    let funcs = all_functions();
    let found = funcs.iter().find(|f| {
        f.name == "submit_transfer_with_policy"
            && f.file == "windows/window_state/file_operation_controller/operations.rs"
    });
    let found = found.expect(
        "`submit_transfer_with_policy` not found. \
         The folding of `pub(in …)` (`fn_scan::fold_visibility_paren`) is broken",
    );
    assert!(
        found.borrows_state(),
        "the signature is mistaken. It is not seen as a function that takes `&mut WindowState`: {}",
        found.signature.trim()
    );
    assert!(
        !found.body.is_empty(),
        "the body is empty. The declaration was picked up but not the content"
    );
}

/// The type-name seeding route works (a dialog opened through a receiver).
///
/// The `.show(` of `let d = PropertyDialog::new(w); d.show(…)` cannot be traced to the receiver's
/// type. Resolving by name would hit even `toast.show(` and turn every route into a false positive,
/// so it is picked up by **the appearance of the type name**. This route has **no violation at the
/// moment** — that is, [`nothing_holds_window_state_across_a_modal_dialog`] stays green even if the
/// route is removed, and cannot notice that it has loosened (#1929 "the holes of a scanner fall to
/// the side of picking up less"). So whether it is picked up is checked directly here.
///
/// At the same time, the side that is left out is checked too. `DialogHelper`, which carries
/// `run_modal_loop`, also has `show_error_message` / `show_login_confirm` (both `MessageBoxW`), so
/// making it an origin by type name would make **every function in which the name `DialogHelper`
/// merely appears an origin**. #1957 put `MessageBoxW` itself among the origins, but that is a
/// route that picks up only [the functions that write it in their body] (`opens_os_modal`),
/// separate from the type-name route — if this loosens, even a function that merely calls a helper
/// that opens no modal (such as `create_font`) becomes an origin.
#[test]
fn the_scanner_seeds_receiver_style_dialogs() {
    let funcs = all_functions();
    let types = modal_types(&funcs);

    for expected in ["PropertyDialog", "TimestampDialog", "SettingsDialog"] {
        assert!(
            types.contains(expected),
            "`{expected}` is not picked up as a type with a modal loop: {types:?}"
        );
    }
    assert!(
        !types.contains(MODAL_LOOP_OWNER),
        "`{MODAL_LOOP_OWNER}` is in the type-name route. Even the helpers of `MessageBoxW` would \
         become origins"
    );

    let find = |name: &str, file: &str| {
        funcs
            .iter()
            .find(|f| f.name == name && f.file == file)
            .unwrap_or_else(|| panic!("`{name}` ({file}) not found. The scan is broken"))
    };
    // Only the type name is written and the `.show(` goes through a receiver — if this is not
    // picked up, the route is dead.
    let receiver_style = find(
        "open_attribute_change",
        "windows/window_state/file_ops_properties.rs",
    );
    assert!(
        !receiver_style.ui_body().contains(MODAL_ENTRY),
        "`open_attribute_change` calls `run_modal_loop` directly. The premise of this check broke"
    );
    assert!(
        opens_modal_dialog(receiver_style, &types),
        "a dialog opened through a receiver could not be made an origin"
    );
    // A function that **merely calls** `DialogHelper::show_error_message` is not made an origin by
    // the type-name route (because it does not write `MessageBoxW` in its body. As for the call
    // side, `calls()` resolves it by the `DialogHelper` qualifier, so it does enter the closure).
    let message_box_only = find("ensure_smb_connected", "keyboard/navigation.rs");
    assert!(
        !opens_modal_dialog(message_box_only, &types),
        "a function that merely calls a helper of `MessageBoxW` is made an origin by the type-name \
         route. The closure spreads without relation"
    );
    assert!(
        !opens_os_modal(message_box_only),
        "a function that does not write `MessageBoxW` in its body is made an origin by the OS \
         modal route"
    );
}

/// The modals that the OS side delivers messages for are among the origins (#1957).
///
/// `MessageBoxW` and `IFileDialog::Show` were out of scope in #1940 / #1942. If this dies,
/// [`nothing_holds_window_state_across_a_modal_dialog`] **stays green** while the routes of
/// confirmation dialogs, error notifications and folder selection drop out of the check entirely
/// (#1929 "the holes of a scanner fall to the side of picking up less"). So whether they are picked
/// up is checked directly.
#[test]
fn the_scanner_seeds_os_modals() {
    let funcs = all_functions();
    let find = |name: &str, file: &str| {
        funcs
            .iter()
            .find(|f| f.name == name && f.file == file)
            .unwrap_or_else(|| panic!("`{name}` ({file}) not found. The scan is broken"))
    };

    // The raw `MessageBoxW`.
    for (name, file) in [
        ("show_error_message", "dialogs/dialog_helper.rs"),
        ("show_login_confirm", "dialogs/dialog_helper.rs"),
        ("confirm_yes_no", "dialogs/dialog_helper.rs"),
        ("confirm_yes_no_default_no", "dialogs/dialog_helper.rs"),
        ("confirm_sweep", "windows/window_state/tag_controller.rs"),
    ] {
        assert!(
            opens_os_modal(find(name, file)),
            "`{name}` ({file}) is not an origin of `MessageBoxW`"
        );
    }

    // `IFileDialog::Show`. `.Show(` alone would get mixed up with other `show`s, so it is looked at
    // together with the type name — this also pins down that the "the type name is needed too" side
    // is in effect.
    let picker = find("browse_for_folder", "dialogs/dialog_helper.rs");
    assert!(
        opens_os_modal(picker),
        "it is not an origin of `IFileOpenDialog::Show`"
    );
    let show_only = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "toast_like".to_string(),
        signature: " fn toast_like() {".to_string(),
        body: "self.dialog.Show(None);\n".to_string(),
    };
    assert!(
        !opens_os_modal(&show_only),
        "a `.Show(` without a type name is made an origin. It hits even the likes of `toast.show(`"
    );
}

/// The shell's Recycle Bin operations are among the origins (#3047).
///
/// They are called through `ShellActionFileSystem` and the dialog comes up in `infrastructure`,
/// which the scanner does not read. If this dies,
/// [`nothing_holds_window_state_across_a_modal_dialog`] **stays green** while a command once again
/// holds `&mut WindowState` across the shell's confirmation — the shape that crashed with
/// `0xC0000374` when the window was closed inside it. So whether they are picked up is checked
/// directly, together with the job's call that must stay out.
#[test]
fn the_scanner_seeds_shell_recycle_bin_dialogs() {
    let funcs = all_functions();
    let seeded: BTreeSet<&str> = funcs
        .iter()
        .filter(|f| f.file.ends_with("file_operation_controller/operations.rs"))
        .filter(|f| opens_shell_dialog(f))
        .map(|f| f.name.as_str())
        .collect();
    assert!(
        seeded.contains("run_recycle_bin_shell_op"),
        "the shell's Recycle Bin operations are not origins: {seeded:?}"
    );

    let job_like = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "undo_like".to_string(),
        signature: " fn undo_like() {".to_string(),
        body: "jm.request_restore_items(paths, fs, hwnd);\n".to_string(),
    };
    assert!(
        !opens_shell_dialog(&job_like),
        "the job's `request_restore_items(` is made an origin. It runs on a worker thread"
    );
}

/// Opening and editing through the shell are among the origins (#3073).
///
/// For a file with the Mark of the Web the shell's security warning runs a nested message loop,
/// and closing the window inside it freed the `WindowState` that `X` / `E` / the launch of a
/// fetched copy still held. If this dies, [`nothing_holds_window_state_across_a_modal_dialog`]
/// stays green while a command calls `ShellExecuteExW` holding `&mut WindowState` again. The side
/// that must stay out is checked too: a dialog's own `self.execute(window)`, with no shell
/// capability in sight.
#[test]
fn the_scanner_seeds_shell_launches() {
    let funcs = all_functions();
    let seeded: BTreeSet<&str> = funcs
        .iter()
        .filter(|f| f.file.ends_with("window_state/file_execute_controller.rs"))
        .filter(|f| opens_shell_dialog(f))
        .map(|f| f.name.as_str())
        .collect();
    for name in ["run_shell_launch", "launch_by_edit_verb"] {
        assert!(
            seeded.contains(name),
            "`{name}` hands an item to the shell but is not an origin: {seeded:?}"
        );
    }
    // The launch of a remote edit through the `edit` verb (#3082).
    let remote_edit: BTreeSet<&str> = funcs
        .iter()
        .filter(|f| f.file.ends_with("window_state/remote_edit_controller.rs"))
        .filter(|f| opens_shell_dialog(f))
        .map(|f| f.name.as_str())
        .collect();
    assert!(
        remote_edit.contains("launch_by_edit_verb"),
        "the remote edit's `edit` verb is not an origin: {remote_edit:?}"
    );

    // The *Properties* verb taken out of the capability (#3170). Its call site is in
    // `run_shell_launch` today, already asserted above, so a stand-in pins the pattern itself.
    let properties = Func {
        file: "dummy.rs".to_string(),
        impl_ty: Some("FilePropertiesController".to_string()),
        name: "show_path_properties".to_string(),
        signature: " fn show_path_properties(state: &mut WindowState) {".to_string(),
        body: "if let Some(shell_fs) = fs.as_shell_actionable() {\n\
               shell_fs.show_properties(&path, hwnd);\n}\n"
            .to_string(),
    };
    assert!(
        opens_shell_dialog(&properties),
        "the shell's *Properties* verb is not an origin"
    );

    let dialog_like = Func {
        file: "dummy.rs".to_string(),
        impl_ty: Some("CountdownDialog".to_string()),
        name: "on_timer".to_string(),
        signature: " fn on_timer(&mut self, window: HWND) {".to_string(),
        body: "Tick::Execute => self.execute(window),\n".to_string(),
    };
    assert!(
        !opens_shell_dialog(&dialog_like),
        "a dialog's own `self.execute(` is made an origin. Only a call on the shell capability is"
    );
}

/// The routes through `DialogService` are among the origins (#1942).
///
/// The caller side is a method call on a trait object, and the scanner cannot trace it to the
/// implementation. If this dies, [`nothing_holds_window_state_across_a_modal_dialog`] **stays
/// green** while the routes of delete confirmation, batch rename, compress / extract / split and
/// duplicate confirmation drop out of the check entirely (#1929 "the holes of a scanner fall to the
/// side of picking up less"). So whether they are picked up is checked directly.
///
/// The side that is left out is checked too. `create_progress_dialog` is modeless (it has no
/// `run_modal_loop` and shows no `MessageBoxW`), so it **must not be made an origin** — if it were,
/// every function that merely shows progress would become an origin. `show_error_message` /
/// `show_confirm_dialog` **did enter** the origins in #1957 (`MessageBoxW` also delivers
/// `AppMessage` inside the OS).
#[test]
fn the_scanner_seeds_dialog_service_calls() {
    let funcs = all_functions();
    let types = modal_types(&funcs);
    let methods = service_modal_methods(&funcs, &types);

    for expected in [
        "show_input_dialog",
        "show_create_dir_dialog",
        "show_delete_confirm_dialog",
        "show_batch_rename_dialog",
        "show_compress_dialog",
        "show_extract_dialog",
        "show_split_dialog",
        "show_duplicate_dialog",
        "show_overwrite_confirm_dialog",
        "show_archive_password_dialog",
        // The 2 of `MessageBoxW` (#1957). The implementation of `show_error_message` only
        // delegates to `DialogHelper::show_error_message`, and neither `MessageBoxW` nor any other
        // service method appears in its body — **a design that follows only the delegation inside
        // the service cannot pick it up**.
        "show_error_message",
        "show_confirm_dialog",
    ] {
        assert!(
            methods.contains(expected),
            "`{expected}` is not picked up as a service method that reaches a modal: {methods:?}"
        );
    }
    // Modeless (a progress dialog with no `run_modal_loop` and no `MessageBoxW`). If this enters
    // the origins, every function that merely shows progress becomes an origin.
    assert!(
        !methods.contains("create_progress_dialog"),
        "`create_progress_dialog` is made an origin. Things that run no modal are counted too: \
         {methods:?}"
    );

    // The real caller side becomes an origin. The receiver of `.show_delete_confirm_dialog(` is
    // `Arc<dyn DialogService>`, so if it is not picked up by name, this goes false.
    let opener = funcs
        .iter()
        .find(|f| {
            f.name == "open_delete_confirm"
                && f.file == "windows/window_state/file_operation_controller/operations.rs"
        })
        .expect("`open_delete_confirm` not found. The scan is broken");
    assert!(
        !opener.ui_body().contains(MODAL_ENTRY),
        "`open_delete_confirm` calls `run_modal_loop` directly. The premise of this check broke"
    );
    assert!(
        opens_modal(opener, &types, &methods),
        "a function that opens through `DialogService` could not be made an origin"
    );
}

/// The delegation inside the service is followed to the end (#1942).
///
/// The implementation of `show_rename_dialog` only calls `self.show_input_dialog(…)`, and the name
/// of a type with a modal loop appears nowhere in it. If a one-level judgment stopped there, **this
/// one alone** would drop out of the origins, and `handle_rename_path` (the route that opens the
/// rename dialog) would silently pass untouched. It is a single miss, so looking only at the list
/// of names in [`the_scanner_seeds_dialog_service_calls`] cannot notice it — this pins down
/// directly that the scan runs to a fixed point.
#[test]
fn the_scanner_follows_service_delegation() {
    let funcs = all_functions();
    let types = modal_types(&funcs);
    let methods = service_modal_methods(&funcs, &types);

    let delegating = funcs
        .iter()
        .find(|f| f.name == "show_rename_dialog" && f.file == SERVICE_IMPL_FILE)
        .expect("the implementation of `show_rename_dialog` not found. The scan is broken");
    assert!(
        !opens_modal_dialog(delegating, &types),
        "a type with a modal loop is visible from the body of `show_rename_dialog`. \
         The premise of this check (delegation only) broke"
    );
    assert!(
        methods.contains("show_rename_dialog"),
        "the delegation is not followed. A method that merely delegates to `show_input_dialog` \
         drops out of the origins"
    );
}

/// The scanner leaves **the part that runs on another thread** out of the closure.
///
/// `run_login` in `command_handler/auth_orchestrator.rs` opens `AuthWaitDialog` (a modal loop)
/// inside `std::thread::spawn` and returns right after. `GetMessageW` runs **the queue of the
/// calling thread**, so main's `wnd_proc` is not re-entered and the caller's borrow is not alive
/// either. Without cutting here, the trace would go back up to callers that hold `&mut WindowState`
/// (such as `handle_gd_login`) and give a **false positive**.
///
/// A call written **after** the spawn must not be cut (that is the continuation on the UI thread).
#[test]
fn the_scanner_stops_at_thread_boundaries() {
    let f = Func {
        file: "dummy.rs".to_string(),
        impl_ty: None,
        name: "caller".to_string(),
        signature: " fn caller(window: HWND) {".to_string(),
        body: "\
std::thread::spawn(move || {
    AuthWaitDialog::show(window, font, service, |_| in_thread(\")(\"));
});
after_spawn(window);
"
        .to_string(),
    };
    let calls = f.calls();
    let has = |n: &str| calls.iter().any(|(_, cn)| cn == n);

    assert!(
        !has("in_thread"),
        "a call inside the spawn is put into the closure. Another thread does not re-enter main's \
         `wnd_proc`: {calls:?}"
    );
    assert!(
        has("after_spawn"),
        "even the call after the spawn is dropped. The parentheses are not matched: {calls:?}"
    );
    assert!(
        !f.ui_body().contains("AuthWaitDialog"),
        "`ui_body` does not drop the inside of the spawn. It gives a false positive on the \
         type-name seeding side"
    );

    // It works on the real thing too. This pins down that the cut is made by structure, not by a
    // named exclusion.
    let funcs = all_functions();
    let run_login = funcs
        .iter()
        .find(|f| f.name == "run_login" && f.file == "command_handler/auth_orchestrator.rs")
        .expect("`run_login` not found. The scan is broken");
    assert!(
        !opens_modal_dialog(run_login, &modal_types(&funcs)),
        "`run_login` is made an origin. The modal inside the spawn is counted"
    );
}

/// No function on a route that opens a modal dialog takes `WindowState` by borrow.
///
/// It names no place, so it also works when the next person who adds a dialog writes the same
/// shape.
#[test]
fn nothing_holds_window_state_across_a_modal_dialog() {
    let funcs = all_functions();
    let types = modal_types(&funcs);

    let methods = service_modal_methods(&funcs, &types);

    let seeds: BTreeSet<usize> = funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| opens_modal(f, &types, &methods))
        .map(|(i, _)| i)
        .collect();

    let offenders: Vec<String> = state_borrowers_reaching(
        &funcs,
        seeds,
        MIN_MODAL_ENTRIES,
        "a function that opens a modal dialog",
    )
    .into_iter()
    .map(|i| format!("{}: {}", funcs[i].file, funcs[i].signature.trim()))
    .collect();

    assert!(
        offenders.is_empty(),
        "A function on a route that opens a modal dialog takes `WindowState` by borrow. \
         `run_modal_loop` delivers messages it does not consume itself, so the exclusive reference \
         overlaps the `&mut WindowState` that the `wnd_proc` re-entered while it is showing \
         creates from `GWLP_USERDATA` (#1940). Post an `AppMessage`, and have the receiving side \
         split the borrow into \"before opening / during the modal / after closing\" without \
         taking `&mut WindowState`:\n{}",
        offenders.join("\n")
    );
}
