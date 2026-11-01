//! The only merge point that opens a popup menu (#1725).
//!
//! # Why it is gathered in one place
//!
//! A popup is a **modal loop** and does not return until it is closed. The own popup's (#853)
//! [`pump`] calls `DispatchMessageW` on the messages it does not consume, and when it falls back
//! to the standard menu (there is no `with_style`, or the window could not be created)
//! `TrackPopupMenu` does the same inside the OS. On either route, while the menu is shown an
//! ordinary `AppMessage` such as `ListDirComplete` **re-enters** main's `wnd_proc`.
//!
//! The re-entry target builds another `&mut WindowState` from `GWLP_USERDATA`. That is, **while a
//! popup is running, not a single exclusive reference to `WindowState` can be kept alive** — if
//! the caller keeps holding one, the exclusive references overlap, which is undefined behavior in
//! Rust. The actual harm can appear in the form "a listing result that arrived while the menu was
//! shown disagrees with the `state` used after the menu is closed".
//!
//! Re-entry also happens from the entrance of `wnd_proc`. If a popup is opened with the shell
//! context menu (#797) attached, the head of `main_window.rs` reads
//! `(*state_ptr).ui.active_shell_menu` and forwards the menu messages — if the outer side holds
//! a `&mut`, the references already overlap there.
//!
//! # Dividing the borrow into 3 sections (the form adopted in the PR#1724 review P2)
//!
//! 1. **Before opening** — the `build` of [`with_state`] receives `&mut WindowState` and returns
//!    the menu and the values to carry over **by value**. The caller decides the return type
//!    first, so nothing that borrows `WindowState` can be put in (the borrow closes here).
//! 2. **During the menu** — zero borrows. A re-entered `AppMessage` may be processed normally.
//! 3. **After closing** — **re-take** from `GWLP_USERDATA` and call `act`. The pointer from the
//!    argument is not reused because, if the window was destroyed during the loop, userdata has
//!    become null and it can stop there.
//!
//! # Gatekeeper
//!
//! This module alone may call `MenuBuilder::show_popup`, and the **functions that open**
//! ([`open`] / [`with_state`]) do not take `WindowState` as an argument. Both are scanned and
//! bound by `tests/popup_state_borrow_test.rs` (it does not name locations, so it applies as it
//! is to the next menu that is added).
//!
//! Only the preparation before opening ([`active_list_anchor`]) borrows `WindowState`. It is
//! called inside `build` — section 1 above — and does not span the modal loop.
//!
//! [`pump`]: crate::presentation::components::popup_menu

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyMenu, GWLP_USERDATA, GetWindowLongPtrW, SendMessageW, WM_COMMAND,
};

use crate::presentation::components::menu_builder::MenuBuilder;
use crate::presentation::windows::window_state::WindowState;

/// The set of the menu to open and the value carried over until after closing.
///
/// Only values that do not borrow `WindowState` can be put in `data` — the `build` of
/// [`with_state`] receives its argument in a form whose lifetime closes at each call (HRTB), so
/// putting something borrowed on it does not type-check.
pub struct PopupRequest<T> {
    /// The assembled menu. The host takes on destroying the `HMENU`.
    pub menu: MenuBuilder,
    /// The menu's owner window.
    pub owner: HWND,
    /// The position to open at (screen coordinates).
    pub at: (i32, i32),
    /// The value passed to the processing after closing.
    pub data: T,
}

impl PopupRequest<()> {
    /// Assembly for when there is no value to carry over.
    pub fn new(menu: MenuBuilder, owner: HWND, at: (i32, i32)) -> Self {
        Self {
            menu,
            owner,
            at,
            data: (),
        }
    }
}

impl<T> PopupRequest<T> {
    /// Attaches the value to carry over until after closing.
    pub fn with_data<U>(self, data: U) -> PopupRequest<U> {
        PopupRequest {
            menu: self.menu,
            owner: self.owner,
            at: self.at,
            data,
        }
    }
}

/// Opens the menu and returns the chosen command id (0 = nothing selected). The `HMENU` is
/// destroyed here.
///
/// Routes that hold no `WindowState` at all (the drive bar's dropdown, the drop menu of a
/// right-drag) use this directly. Routes that touch `WindowState` must use [`with_state`] — so
/// that the borrow is never spanned outside this module.
///
/// # Safety
///
/// Call it from the UI thread. `owner` must be a valid window.
pub unsafe fn open(menu: MenuBuilder, owner: HWND, at: (i32, i32)) -> usize {
    let cmd = unsafe { menu.show_popup(owner, at.0, at.1) };
    // The `HMENU` made by `CreatePopupMenu` is destroyed by ourselves (submenus hang off the
    // parent, so they go with it). The icons' `HBITMAP`s are released by `MenuBuilder`'s `Drop`.
    unsafe {
        let _ = DestroyMenu(menu.build());
    }
    cmd
}

/// Opens a popup for a route that touches `WindowState`, without spanning the borrow.
///
/// If `build` returns `None`, it is not opened. `act` is **called even when nothing was chosen**
/// (0 is passed) — the side that showed the menu often has cleanup to fold away on closing
/// (releasing a shell menu, etc.).
///
/// # Why `act` returns "what to do later"
///
/// Sending `WM_COMMAND` or executing a shell item **itself re-enters `wnd_proc` again**
/// (`SendMessageW` is synchronous, and `IContextMenu::InvokeCommand` may show a dialog). If it is
/// called inside `act`, it then overlaps the borrow that `act` holds — the same shape that was
/// fixed for the popup just shifts back by one. So `act` **returns what to do as a closed value**,
/// and the host executes it after closing the borrow. The caller decides the return type first,
/// so nothing that borrows `WindowState` can be put in here either. When nothing is to be done,
/// return `|| {}`.
///
/// # Safety
///
/// `window` is the main window, and `GWLP_USERDATA` must hold a valid `WindowState` (or null).
/// Call it from the UI thread.
pub unsafe fn with_state<T, A: FnOnce()>(
    window: HWND,
    build: impl FnOnce(&mut WindowState) -> Option<PopupRequest<T>>,
    act: impl FnOnce(&mut WindowState, usize, T) -> A,
) {
    // --- 1. Before opening: take out the needed values and close the borrow ---
    let Some(request) = (unsafe { state_of(window) }).and_then(build) else {
        return;
    };
    let PopupRequest {
        menu,
        owner,
        at,
        data,
    } = request;

    // --- 2. During the menu: zero borrows of WindowState ---
    let cmd = unsafe { open(menu, owner, at) };

    // --- 3. After closing: re-take, then execute ---
    let Some(state) = (unsafe { state_of(window) }) else {
        return;
    };
    let after = act(state, cmd, data);

    // --- 4. After closing the borrow, execute what may re-enter ---
    after();
}

/// The screen coordinates at which to show a popup (a little inside the top-left of the active
/// pane's file list).
///
/// **It is not shown at the cursor position.** This is used for popups that can also be opened
/// from the keyboard / the command palette (the user-command launcher #867, the tag quick
/// assignment #1410), and showing them at the mouse cursor's position could open them "somewhere
/// on another monitor". A corner of the file list is always on screen and near the operation
/// target.
///
/// When there is no file list yet (right after startup, headless), it falls to the top-left of the
/// window.
pub fn active_list_anchor(state: &WindowState, window: HWND) -> (i32, i32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let target = state
        .ui
        .pane_manager
        .panes
        .get(state.ui.pane_manager.active_pane_index())
        .and_then(|pane| pane.active_tab().list_view.as_ref())
        .map(|list_view| list_view.get_handle())
        .filter(|hwnd| !hwnd.0.is_null())
        .unwrap_or(window);

    let mut rect = RECT::default();
    // SAFETY: A valid window handle and a RECT to write into are passed.
    if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
        return (0, 0);
    }
    let offset = state.ui.theme_state.theme.scale(8);
    (rect.left + offset, rect.top + offset)
}

/// Borrows `WindowState` from the main window's `GWLP_USERDATA`.
///
/// The entrance for processing that spans a modal loop to cut the borrow into pieces and take it
/// up again. By **re-taking here instead of reusing the raw pointer received as an argument**, it
/// becomes `None` if the window was destroyed during the loop.
///
/// It is not popup-only. The side that opens a modal dialog (#1940, each handler of
/// `AppMessage::ShowModalDialog`) also makes the borrows of section 1 and section 3 from here —
/// the convention that binds them is the same (`tests/modal_dialog_borrow_test.rs`), so the
/// re-take entrance is also one.
///
/// # Safety
///
/// While the returned reference is alive, do not create another mutable reference to the same
/// window's `WindowState` (i.e. do not run the message loop while holding this reference).
pub unsafe fn state_of<'a>(window: HWND) -> Option<&'a mut WindowState> {
    // Tests run with `HWND(null)`, so the installed `WindowState` is looked at first (#1942, the
    // module comment of `crate::tests::modal_pump`). If none is installed, the product's route as
    // it is — the default is null, so all the product bears is one thread-local read.
    //
    // **While one is installed, `window` is not looked at.** The foothold can handle only one
    // `WindowState`, and writing a test that spans several windows would mean rebuilding this
    // re-take entrance too (the same reason `with_modal_pump` forbids nesting).
    if let Some(ptr) = crate::tests::modal_pump::installed_state() {
        return Some(unsafe { &mut *ptr });
    }
    let ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut WindowState;
    (!ptr.is_null()).then(|| unsafe { &mut *ptr })
}

/// Routes the chosen item to the main window as `WM_COMMAND`.
///
/// `TPM_RETURNCMD` only returns the selection as the return value and does not send `WM_COMMAND`
/// automatically, so routes that want to merge into the same dispatch as the menu bar and the
/// command palette pass through this. 0 (nothing selected) is not sent.
///
/// # Safety
///
/// Call it from the UI thread. `window` must be the main window.
pub unsafe fn forward_as_command(window: HWND, cmd: usize) {
    if cmd == 0 {
        return;
    }
    unsafe {
        SendMessageW(
            window,
            WM_COMMAND,
            Some(WPARAM(cmd & 0xFFFF)),
            Some(LPARAM(0)),
        );
    }
}
