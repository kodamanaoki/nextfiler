//! Runs the modal dialog "post -> deliver" synchronously from tests, without a window (#1942).
//!
//! # Why it is needed
//!
//! Every operation that used to open a modal through `DialogService` was turned into a post of
//! [`AppMessage::ShowModalDialog`], so that it does not enter `run_modal_loop` while holding
//! `&mut WindowState` (the convention of `tests/modal_dialog_borrow_test.rs`). The delivery
//! target does **not take** `&mut WindowState` **as an argument** and takes the borrow again
//! through [`popup_host::state_of`], so it needs a real window that carries the `WindowState` in
//! `GWLP_USERDATA`.
//!
//! The tests run with `HWND(null)`, and posting to it makes `PostMessageW` fail and nothing
//! happens — so as it stands, every test of the form "hit the entry point and look at the
//! outcome" would pass through without checking anything. The reason for **not creating a window
//! to solve this** is that unit tests have no precedent for creating a Win32 window, and doing so
//! would take on new behavior under headless and parallel runs. Instead, a seam is placed at both
//! ends of the route — the post slot ([`post_app_message`]) and the re-borrow slot
//! ([`popup_host::state_of`]). It is the same idea as the seam that `send_key_event_via` has for
//! the same reason.
//!
//! # What it preserves
//!
//! The tests go through **the same route as the product** (the entry point posts -> the delivery
//! target re-borrows and splits the work into 3 stages), so they do not degrade into a thin check
//! that only looks at "it was posted". What is swapped is only
//!
//! - the **source** from which `state_of` makes the borrow (`GWLP_USERDATA` -> the raw pointer
//!   that was installed)
//! - the **carrier** of `ShowModalDialog` (the message queue -> the queue in this place)
//!
//! and both the way the stages are split and the contents of the delivery target are the
//! product's own, running as they are.
//!
//! # Why it is not `#[cfg(test)]`
//!
//! The integration tests under `tests/` (such as the deletion route in `window_state_test.rs`)
//! also hit the entry points directly. What they see is `nextfiler` **built as a library**, so
//! nothing marked `#[cfg(test)]` is in it. If this scaffold were `#[cfg(test)]`, only the
//! integration tests could not see where a post goes, and would pass through — it is put here for
//! the same reason that `MockDialogService` / `MockFileSystem` are placed in this `crate::tests`
//! and are **shipped in the product too**.
//!
//! All that the product route bears is reading the thread-local of [`installed_state`] once. Only
//! [`with_modal_pump`] installs anything, and the default is null — when nothing is installed,
//! `state_of` and `post_app_message` both behave as before.
//!
//! # Scope
//!
//! It captures **only two**: [`AppMessage::ShowModalDialog`] and [`AppMessage::NotifyUser`]
//! (#1957). Other messages flow to `PostMessageW` as before (and fail with `HWND(null)`), so the
//! behavior seen by the side that checks whether a post succeeded does not change.
//!
//! # Posts that may be pumped / must not be pumped
//!
//! The delivery target **runs as the product's own**. What can be swapped is only what goes
//! through `DialogService` (`MockDialogService` returns the answer); everything else — a raw
//! `MessageBoxW`, `IFileDialog`, a dialog that creates its own window — **shows a real window**.
//! Pumping it from a test makes CI stop until a person closes it (the same accident as #1922).
//!
//! **Which side a post is on is decided by the exhaustive `match` of [`cannot_pump`]** (a prose
//! warning cannot protect it. Pumping the side that cannot be pumped makes [`drain`] panic, so
//! it shows up as red instead of a hang). An entry point that goes through a delivery target that
//! cannot be pumped must be pinned on the side of the pure function that builds the material of
//! the post (`treeview_notify_handler::tests::the_login_request_keeps_the_business_split` is that
//! form).
//!
//! [`popup_host::state_of`]: crate::presentation::windows::window_state::popup_host::state_of
//! [`AppMessage::ShowModalDialog`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog
//! [`post_app_message`]: crate::presentation::windows::main_window::app_message::post_app_message

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::HWND;

use crate::presentation::windows::main_window::app_message::{AppMessage, ModalDialogKind};
use crate::presentation::windows::window_state::WindowState;

thread_local! {
    /// The `WindowState` that [`with_modal_pump`] installed. While nothing is installed it is
    /// null, and then `state_of` and `post_app_message` both stay on the product's route.
    static STATE: Cell<*mut WindowState> = const { Cell::new(std::ptr::null_mut()) };
    /// The queue of captured posts. The second element says whether the post was counted by the
    /// built-in command sequence (#1536) — it stands in for the mark the product puts on `WPARAM`,
    /// and the count is reverted once the post is delivered.
    static PENDING: RefCell<Vec<(AppMessage, bool)>> = const { RefCell::new(Vec::new()) };
}

/// The upper limit of deliveries that one [`with_modal_pump`] runs.
///
/// A delivery target may post again (something with two steps, such as confirm -> execute), so
/// one round is not enough. An infinite loop would hang the test and make the cause unreadable,
/// so exceeding the limit panics.
const MAX_ROUNDS: usize = 8;

/// The `WindowState` that the test installed (`None` if nothing is installed).
///
/// `popup_host::state_of` looks at this first.
pub fn installed_state() -> Option<*mut WindowState> {
    let ptr = STATE.with(|s| s.get());
    (!ptr.is_null()).then_some(ptr)
}

/// Captures a post that is a capture target (`ShowModalDialog` / `NotifyUser`). If it is not a
/// target, or no scaffold is installed, it **returns it as is** (the value is not dropped, so
/// that the caller can send it again to the product's route).
///
/// `post_app_message` looks at this first.
// `AppMessage` is large (a variant carries a target or a file system), but boxing it would add
// one extra allocation on the side that does not capture — the product's route. What is returned
// is "the original value that was not posted", so it is handed back as is and the caller sends it
// to `PostMessageW`.
#[allow(clippy::result_large_err)]
pub fn capture(msg: AppMessage, counted: bool) -> Result<(), AppMessage> {
    if !matches!(
        msg,
        AppMessage::ShowModalDialog(_) | AppMessage::NotifyUser(_)
    ) || installed_state().is_none()
    {
        return Err(msg);
    }
    PENDING.with(|q| q.borrow_mut().push((msg, counted)));
    Ok(())
}

/// Installs `state`, calls `f`, and sends the modals / notifications posted in it to their
/// delivery targets.
///
/// A test uses it like this — `f` is **the entry-point call as before**, and the posted modal is
/// delivered before it returns:
///
/// ```ignore
/// with_modal_pump(&mut state, |s, w| FileOperationController::handle_delete_paths(s, w));
/// ```
///
/// `f` receives `HWND(null)`. The delivery target gets the `state` installed here from
/// `state_of`, so no window is needed.
///
/// Nesting is forbidden (panic). If the installed raw pointer were doubled, it would become
/// unclear which of them is alive.
pub fn with_modal_pump<R>(
    state: &mut WindowState,
    f: impl FnOnce(&mut WindowState, HWND) -> R,
) -> R {
    assert!(
        installed_state().is_none(),
        "`with_modal_pump` cannot be nested"
    );
    assert!(
        PENDING.with(|q| q.borrow().is_empty()),
        "the previous delivery is left over. `capture` is called outside `with_modal_pump`"
    );

    let window = HWND(std::ptr::null_mut());
    let ptr: *mut WindowState = state;
    STATE.with(|s| s.set(ptr));
    // Always uninstall it, even on a panic while it is installed — if the uninstall were missed,
    // a following test would grab **another test's** `WindowState` (thread-locals are reused per
    // test thread). `f` is also given a reference **rebuilt from the raw pointer**. If `state`
    // were passed directly, the `&mut` created there would invalidate the tag of the `ptr` taken
    // above (Stacked Borrows), and the following `drain` / `state_of` would end up using an
    // invalidated pointer. Rebuilding it lines up the parent-child relation.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ptr` was just made from `&mut WindowState`, and is used only during this call.
        let value = f(unsafe { &mut *ptr }, window);
        drain(window, ptr);
        value
    }));
    STATE.with(|s| s.set(std::ptr::null_mut()));
    PENDING.with(|q| q.borrow_mut().clear());
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// If this delivery target cannot be pumped from the scaffold, returns its variant name (#1957).
///
/// Only **what opens a dialog through `DialogService`** can be pumped. In tests
/// `MockDialogService` returns the answer, so no window appears. A raw `MessageBoxW`,
/// `IFileDialog::Show`, and a dialog that creates its own window **show a real one when pumped
/// from the scaffold, and CI stops waiting for a person's operation** (the same kind of accident
/// as #1922).
///
/// **The `match` is exhaustive so that whoever adds a variant must decide which side it is on.**
/// If a variant were left out of the list, the next person to wrap an entry point in
/// `with_modal_pump` would find out as "the test never returns" — a prose warning cannot protect
/// it.
fn cannot_pump(kind: &ModalDialogKind) -> Option<&'static str> {
    use ModalDialogKind as K;
    match kind {
        // --- Through `DialogService` (the mock answers). May be pumped. ---
        K::ExitConfirm { .. }
        | K::ApplyViewPropsConfirm { .. }
        | K::UnblockConfirm { .. }
        // The shell's Recycle Bin operations (#3047) go through the FS's `ShellActionFileSystem`,
        // which `MockFileSystem` answers without a window.
        | K::RecycleBinShellOp(_)
        // The same for opening / editing through the shell (#3073): `MockFileSystem` records the
        // call and launches nothing.
        | K::ShellLaunch(_)
        | K::BulkEditConfirm { .. }
        | K::RemoteEditUpload { .. }
        | K::UserCommandPrompt { .. }
        | K::TransferConfirm { .. }
        | K::DuplicateConfirm { .. }
        | K::DeleteConfirm { .. }
        | K::DuplicateName { .. }
        | K::DuplicateResult { .. }
        | K::DuplicateOptions
        // Both the options dialog and the choice of the save destination go through
        // `DialogService` (#1366).
        | K::ExportList { .. }
        | K::TransferDestination { .. }
        | K::CreateLinks { .. }
        | K::TransferToRegisteredFolder { .. }
        | K::RegisteredFolders
        | K::RenameItem { .. }
        | K::BatchRename { .. }
        | K::CreateDir { .. }
        | K::ExcludeTransfer { .. }
        // The preview of automatic sorting (#1368) also goes through `DialogService`.
        | K::SimilarSort { .. }
        | K::Compress { .. }
        | K::Extract { .. }
        | K::Split { .. }
        | K::Join { .. }
        | K::ArchivePassword { .. }
        | K::ArchivePasswordEntry { .. }
        | K::SyncPreview { .. }
        | K::FileVerify { .. }
        // The checksum creation dialog and the verification result also go through
        // `DialogService` (#1391).
        | K::ChecksumCreate { .. }
        | K::ChecksumVerify { .. }
        | K::TextConvert { .. }
        // The confirmation of image re-encoding (#2016) also goes through `show_confirm_dialog`.
        | K::ImageReencodeConfirm { .. }
        // Batch file creation (#2678) also goes through `DialogService`.
        | K::BulkCreateFiles { .. }
        | K::FolderCompare
        // Saving a tab set (input + overwrite confirmation) and the delete confirmation (#1396)
        // also go through `DialogService`.
        | K::TabSetSave
        | K::TabSetDelete(_)
        // Renaming a tab (#1437) also goes through `show_input_dialog`.
        | K::TabRename { .. }
        // The confirmation of a forced disconnect (#1378) also goes through
        // `show_confirm_dialog`.
        | K::ConfirmForceDisconnect { .. } => None,

        // --- A raw `MessageBoxW` (the 2 that #1957 turned into posts). ---
        K::CloudLoginConfirm(_) => Some("CloudLoginConfirm"),
        K::TagSweepConfirm { .. } => Some("TagSweepConfirm"),

        // --- `IFileDialog::Show` (#1957). ---
        K::SettingsExport => Some("SettingsExport"),
        K::SettingsImport => Some("SettingsImport"),

        // --- A dialog that creates its own window (the side that has `run_modal_loop`). ---
        K::Settings => Some("Settings"),
        K::ShortcutHelp => Some("ShortcutHelp"),
        K::About => Some("About"),
        K::NotificationHistory => Some("NotificationHistory"),
        K::OperationLog { .. } => Some("OperationLog"),
        K::UndoHistory => Some("UndoHistory"),
        K::VirtualTrash => Some("VirtualTrash"),
        K::FileTypeSummary { .. } => Some("FileTypeSummary"),
        K::TagManage => Some("TagManage"),
        K::TagRules => Some("TagRules"),
        K::GoTo => Some("GoTo"),
        K::SmbConnect { .. } => Some("SmbConnect"),
        K::SmbConnections => Some("SmbConnections"),
        // The OS standard network drive assignment dialog (`WNetConnectionDialog1W`, #1378).
        K::MapNetworkDrive { .. } => Some("MapNetworkDrive"),
        K::SftpConnect { .. } => Some("SftpConnect"),
        K::FtpConnect { .. } => Some("FtpConnect"),
        K::WebDavConnect { .. } => Some("WebDavConnect"),
        K::S3Connect { .. } => Some("S3Connect"),
        K::SeafileConnect { .. } => Some("SeafileConnect"),
        K::MegaConnect { .. } => Some("MegaConnect"),
        K::ConnectionsManage => Some("ConnectionsManage"),
        K::CloudManage => Some("CloudManage"),
        K::SharepointSite => Some("SharepointSite"),
        K::TransferReport { .. } => Some("TransferReport"),
        K::AttributeChange { .. } => Some("AttributeChange"),
        K::TimestampChange { .. } => Some("TimestampChange"),

        // --- A custom pop-up (the modal loop of `popup_menu::session`, #1359). ---
        K::TransferCascadeMenu { .. } => Some("TransferCascadeMenu"),
    }
}

/// Stands in for the main window being destroyed while a modal is up (#3047).
///
/// In the product, `WM_CLOSE` processed inside a nested message loop runs `DestroyWindow`, and
/// from `WM_NCDESTROY` on `popup_host::state_of` returns `None`. This takes the installed state
/// away so that the delivery target sees the same: it must take the borrow again after the modal
/// and stop there. Only the view through `state_of` changes; the `WindowState` the test owns stays
/// alive, so the test can still assert that nothing was written to it.
///
/// Does nothing if no scaffold is installed.
pub fn simulate_window_destroyed() {
    STATE.with(|s| s.set(std::ptr::null_mut()));
}

/// Delivers the accumulated posts **on the spot** (#1961).
///
/// The product's modal loop runs `GetMessageW` / `DispatchMessageW`, so **a post that arrives
/// while a modal is open is delivered on the spot** (`DialogHelper::run_modal_loop`). The
/// [`drain`] of this scaffold runs only after `f` returns, so as it stands it can reproduce only
/// the sequential form where "the second arrives after the first is finished". A test that
/// writes two posts stacked at the same time (this is what #1961 measured) calls this from the
/// while-shown hook of `MockDialogService`.
///
/// Does nothing if no scaffold is installed.
pub fn deliver_pending() {
    let Some(state_ptr) = installed_state() else {
        return;
    };
    drain(HWND(std::ptr::null_mut()), state_ptr);
}

/// Delivers the accumulated posts until no new ones are stacked.
fn drain(window: HWND, state_ptr: *mut WindowState) {
    for _ in 0..MAX_ROUNDS {
        let batch: Vec<(AppMessage, bool)> = PENDING.with(|q| std::mem::take(&mut *q.borrow_mut()));
        if batch.is_empty() {
            return;
        }
        for (msg, counted) in batch {
            use crate::presentation::windows::window_state::CommandSequenceController;
            // As in the product's delivery (`app_messages::handle`), a counted post notes the value
            // to compare before the delivery, and after the delivery reverts the count and has
            // the sequence reviewed.
            let mark = counted.then(|| unsafe {
                CommandSequenceController::on_counted_modal_opening(window, state_ptr)
            });
            // SAFETY: `state_ptr` comes from the `&mut WindowState` that `with_modal_pump`
            // received, and is valid only during this call. As in the product, the delivery
            // target holds the borrow in small pieces by itself.
            unsafe {
                use crate::presentation::windows::main_window::app_messages;
                match msg {
                    AppMessage::ShowModalDialog(kind) => {
                        if let Some(name) = cannot_pump(&kind) {
                            panic!(
                                "`ModalDialogKind::{name}` cannot be pumped by `with_modal_pump`. \
                                 The delivery target shows a real window (a raw `MessageBoxW` / \
                                 `IFileDialog` / a custom dialog), so pumping it makes the test \
                                 stop waiting for a person's operation. Pin it on the side of the \
                                 pure function that builds the material of the post \
                                 (`treeview_notify_handler::tests::the_login_request_keeps_the_business_split` \
                                 is that form)"
                            );
                        }
                        app_messages::open_modal_dialog(window, state_ptr, kind)
                    }
                    AppMessage::NotifyUser(notification) => {
                        app_messages::notify_user(window, state_ptr, notification)
                    }
                    _ => unreachable!("a variant that `capture` does not accept is in the queue"),
                }
                // As in the product, the state is taken again after the delivery (#3047): the
                // window may have been destroyed inside it (`simulate_window_destroyed`).
                if let Some(mark) = mark {
                    let live = installed_state().unwrap_or(std::ptr::null_mut());
                    CommandSequenceController::on_counted_modal_delivered(window, live, mark);
                }
            }
        }
    }
    panic!("delivery of posts does not finish in {MAX_ROUNDS} rounds. A target keeps posting");
}
