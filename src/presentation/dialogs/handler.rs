use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::dialog_theme;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::SetTextColor;

const WM_DPICHANGED: u32 = 0x02E0;

thread_local! {
    /// Pending `WM_CLOSE`s that arrived while the state was borrowed (per window handle, #2335).
    ///
    /// If a `WM_CLOSE` whose borrow failed is dropped into `DefWindowProcW`, the default
    /// processing's `DestroyWindow` bypasses the decision of `on_close` (such as the progress
    /// dialog's "the × does not destroy it", #2037) and the window is destroyed. So only a mark is
    /// set, and the frame that holds the borrow lets `on_close` decide at its end. It is not
    /// re-posted to ourselves because a nested loop (such as `MessageBoxW`) would take it out at
    /// once, fail the borrow and re-post again, spinning idle for the whole time of the loop.
    static PENDING_CLOSE: std::cell::RefCell<std::collections::HashSet<isize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

fn set_pending_close(window: HWND) {
    PENDING_CLOSE.with(|p| p.borrow_mut().insert(window.0 as isize));
}

/// Withdraws the pending mark and returns whether it was set.
fn take_pending_close(window: HWND) -> bool {
    PENDING_CLOSE.with(|p| p.borrow_mut().remove(&(window.0 as isize)))
}

/// Handles a `WM_CLOSE` that arrived during a borrow and was held pending, just before the frame
/// that holds the borrow returns (#2335).
///
/// As with a normal `WM_CLOSE`, it goes through `on_message` first and falls to `on_close` if that
/// returns `None` — if only `on_close` were called, the decision of a dialog that picks up
/// `WM_CLOSE` in `on_message` would be bypassed only on the pending route. Another one may arrive
/// again during the handling (in a nested loop), so it loops until the mark is empty. If the
/// window is destroyed, the pending mark has already been withdrawn at `WM_NCDESTROY`, so it is
/// not called on a destroyed window.
fn drain_pending_close<T: DialogHandler>(state: &mut T, window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, WM_CLOSE};
    while unsafe { IsWindow(Some(window)) }.as_bool() && take_pending_close(window) {
        if state
            .on_message(window, WM_CLOSE, WPARAM(0), LPARAM(0))
            .is_none()
        {
            state.on_close(window);
        }
    }
}

/// Splits the `wParam` of `WM_COMMAND` into (control id, notification code).
///
/// For a `WM_COMMAND` from a menu / accelerator the notification code is 0 / 1 respectively, and
/// `BN_CLICKED` of a button is also 0, so **an arm that branches on the id alone keeps working
/// as before without looking at the notification code**. Only the arms that pick up a control that
/// sends several notifications under the same id (LISTBOX, COMBOBOX, EDIT) must look at it.
pub fn command_parts(wparam: WPARAM) -> (i32, u32) {
    let id = (wparam.0 & 0xFFFF) as i32;
    let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
    (id, code)
}

pub trait DialogHandler: Sized {
    fn on_create(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    /// Handles `WM_COMMAND`.
    ///
    /// `code` is the notification code (the HIWORD of `wParam`). **An arm that picks up the id of a
    /// list, combo box or input field must always narrow by it** — otherwise the same arm also runs
    /// for notifications that the control sends for reasons other than a selection change, such as
    /// `LBN_SETFOCUS` / `LBN_KILLFOCUS` / `LBN_DBLCLK`. It breaks in the form where merely having
    /// the focus enter or leave the list reverts the value being edited to the value of the
    /// selected row (#1946). An arm that picks up only buttons and menus may ignore it as `_code`.
    fn on_command(&mut self, _window: HWND, _id: i32, _code: u32) -> LRESULT {
        LRESULT(0)
    }
    /// Handles `WM_CLOSE` (× / Alt+F4). The default closes the window.
    ///
    /// A `WM_CLOSE` that arrives while another handler is borrowing the state (such as inside a
    /// nested message loop) is not called on the spot, but right after returning from the handler
    /// that holds the borrow. **However many arrive during one borrow, they are combined into one
    /// call** (one that arrives anew inside that call makes one more). If the window is already
    /// destroyed by then, it is not called. If `on_message` returns `Some` for `WM_CLOSE`, the
    /// pending ones are received there too (#2335).
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        DialogHelper::restore_parent_and_close(_window);
        LRESULT(0)
    }
    /// Called exactly once when the window is destroyed. It arrives whichever way it is closed (OK
    /// / Enter / Esc / × / a `DestroyWindow` from outside), so the cleanup of resources that share
    /// the window's lifetime may be written here.
    ///
    /// **`window` may already be destroyed.** If it is closed from inside a handler that is
    /// borrowing the state (`on_command` / `on_close` / `on_message` / `on_dpi_changed`) with
    /// [`DialogHelper::restore_parent_and_close`] or the like, the synchronously delivered
    /// `WM_DESTROY` cannot borrow the state, so `dialog_wnd_proc` calls this instead, just before
    /// it returns that borrow. By then the child controls and the window are already destroyed, and
    /// `GetDlgItem` and `KillTimer` fail (both are cleaned up together with the destruction, so
    /// write it in a way that tolerates the failure).
    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    /// Receives messages that have no dedicated handling. Returning `Some` takes priority over the
    /// default handling.
    ///
    /// **`WM_DESTROY` / `WM_NCDESTROY` do not arrive.** Write the window cleanup in
    /// [`Self::on_destroy`]. When they used to be passed here, returning `Some` for `WM_DESTROY`
    /// skipped `on_destroy` and the reclaim of the modeless state altogether (#2334).
    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }

    /// Returns true if the dialog is modal. If false, the state pointer
    /// in `GWLP_USERDATA` will be re-acquired (`Rc::from_raw`) and dropped
    /// automatically during `WM_DESTROY`, then `GWLP_USERDATA` is cleared to 0
    /// so the following `WM_NCDESTROY` cannot touch the freed state.
    /// When the window is destroyed from inside a handler that holds the state
    /// borrow (`on_command` / `on_close` / ...), the same reclaim happens instead
    /// at the end of that handler's frame (`finish_destroy`), after `WM_NCDESTROY`.
    fn is_modal(&self) -> bool {
        true
    }

    fn on_dpi_changed(&mut self, _window: HWND, _new_dpi: u32, _suggested_rect: &RECT) -> LRESULT {
        LRESULT(0)
    }

    /// Replaces the text color of one STATIC control (the "newer" / "larger" emphasis of #801).
    ///
    /// With `None` (the default) it is drawn with the common theme colors. The background color
    /// cannot be changed — the emphasis concerns the text color only, and starting to paint the
    /// surface differently would require rebuilding both dark and high contrast.
    ///
    /// **The palette is received as an argument** (the implementation must not call `palette_for`
    /// again). What is passed is the palette of the side that received `WM_CTLCOLORSTATIC` (the
    /// dialog body or a container), and only there is the creation-time mode burned in. A plain
    /// STATIC has no mode burned in, so resolving from `ctl` re-reads the current system settings,
    /// and when the theme or high contrast is switched while the dialog stays open, the background
    /// and normal text stay as at creation while only the emphasized text moves to the new palette,
    /// giving an unreadable combination (pointed out in the PR#1149 review). Passing it as an
    /// argument makes that mix-up impossible.
    fn ctl_text_color(
        &self,
        _ctl: HWND,
        _palette: &dialog_theme::DialogPalette,
    ) -> Option<windows::Win32::Foundation::COLORREF> {
        None
    }

    /// Returns the top y-coordinate of the button area.
    /// If `Some(y)` is returned, the area below y will be painted with
    /// `COLOR_BTNFACE` background and a separator line will be drawn at y.
    /// If `None` (default), no custom painting is performed.
    fn button_area_top(&self) -> Option<i32> {
        None
    }
}

/// Answers `WM_CTLCOLORSTATIC` with the text color the handler specified, if any (#801).
///
/// The background is the same as in the common route (the theme brush in dark, `COLOR_WINDOW` in
/// light), so the handler only has to decide the text color. If none is specified, it returns
/// `None` and falls to the common route.
///
/// The palette is **resolved once here and handed to the handler**. Only the `window` that
/// received the message (the side where the creation-time mode is burned in) can be used for
/// resolving; resolving from the HWND of a child control would ignore the freeze and read the
/// current system settings (pointed out in the PR#1149 review).
fn handler_text_color<T: DialogHandler>(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    use windows::Win32::Graphics::Gdi::{HDC, SetBkColor, SetBkMode, TRANSPARENT};
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if state_ptr.is_null() {
        return None;
    }
    let palette = dialog_theme::palette_for(window);
    let state = unsafe { (*state_ptr).try_borrow() }.ok()?;
    let color = state.ctl_text_color(HWND(lparam.0 as *mut _), &palette)?;
    drop(state);

    let hdc = HDC(wparam.0 as *mut _);
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        SetBkColor(hdc, palette.window_bg);
    }
    Some(LRESULT(dialog_theme::static_bg_brush(&palette).0 as isize))
}

/// Cleanup when the window is destroyed (`on_destroy` and the reclaim of the modeless state).
///
/// It is called from 2 places — when `WM_DESTROY` could borrow the state, and when the window was
/// destroyed inside a frame that holds the borrow (the end of [`dialog_wnd_proc`]). Only one of
/// them runs. If the former could run, nobody was borrowing, so no frame exists to make the latter
/// judgment.
fn finish_destroy<T: DialogHandler>(
    mut state: std::cell::RefMut<'_, T>,
    state_ptr: *const std::cell::RefCell<T>,
    window: HWND,
) -> LRESULT {
    let res = state.on_destroy(window);
    let is_modal = state.is_modal();
    drop(state);
    // The handling of ownership splits between modal and modeless:
    // - Modal: the caller (outside run_modal_loop) keeps holding the `Rc`, so it is not freed
    //   here. GWLP_USERDATA keeps pointing at the live pointer.
    // - Modeless: the one share this window holds is given up here with `Rc::from_raw`. In most
    //   dialogs this is the only share, so it simply becomes a free. When the caller also holds a
    //   share, as with the progress dialog, the allocation remains, but **the window giving up
    //   its own share does not change** (#2036).
    //   If GWLP_USERDATA is not cleared to 0 after freeing, the WM_NCDESTROY that Win32 sends next
    //   reads the freed pointer and calls try_borrow_mut(), a UAF (the null check passes because
    //   the pointer value remains). If the window is already destroyed the clear is a no-op, but
    //   then WM_NCDESTROY is also done.
    if !is_modal {
        unsafe {
            let _ = Rc::from_raw(state_ptr as *mut std::cell::RefCell<T>);
        }
        DialogHelper::clear_state_ptr(window);
    }
    res
}

/// # Safety
///
/// This function is intended to be used as a Win32 window procedure.
/// It assumes that `GWLP_USERDATA` contains a valid pointer to `RefCell<T>`,
/// where `T` implements `DialogHandler`. This pointer must have been
/// correctly initialized during `WM_CREATE`.
pub unsafe extern "system" fn dialog_wnd_proc<T: DialogHandler>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IsWindow, WM_CLOSE, WM_COMMAND,
        WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
        WM_DESTROY, WM_NCDESTROY,
    };

    if message == WM_CREATE {
        let state_ptr =
            DialogHelper::store_state_ptr(window, lparam) as *const std::cell::RefCell<T>;
        if let Some(state_ref) = unsafe { state_ptr.as_ref() }
            && let Ok(mut state) = state_ref.try_borrow_mut()
        {
            let res = state.on_create(window);
            // Each dialog finishes creating its controls in on_create, so this is the common
            // "right after the children are in place" for all dialogs. The distribution of the
            // theme is done at this single point (#903).
            if res.0 != -1 {
                drop(state);
                dialog_theme::apply_to_dialog(window);
                // The pending `WM_CLOSE` that arrived inside a nested loop of `on_create` (#2335).
                // So that `on_close` does not destroy a window that is still being created, it is
                // posted again so that it arrives as a normal `WM_CLOSE` after creation is done
                // (the nested loop has already ended, so the idle spin of re-posting does not
                // occur).
                if take_pending_close(window) {
                    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                    let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
            }
            return res;
        }
        return LRESULT(-1);
    }

    // WM_CTLCOLOR*: in the dark theme a dark brush is returned (#903). In the light theme too, the
    // background of labels and the like is unified to the dialog background color (COLOR_WINDOW)
    // (the default processing uses COLOR_BTNFACE, which makes a gray band). The light/dark branch
    // is held entirely by `dialog_theme::on_ctl_color` — putting the same branch here would
    // multiply it into 2 places together with the container subclass side, and an accident of
    // fixing only one of them would occur (#1263).
    if matches!(
        message,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) {
        // The dialog-specific text color (#801) is looked at before the theme's uniform palette.
        // If this were placed after, `on_ctl_color` would answer first in dark, and the emphasis
        // would take effect only in light.
        if message == WM_CTLCOLORSTATIC
            && let Some(res) = handler_text_color::<T>(window, wparam, lparam)
        {
            return res;
        }
        if let Some(res) = dialog_theme::on_ctl_color(window, message, wparam, lparam) {
            return res;
        }
    }

    // WM_ERASEBKGND: the window class's hbrBackground is fixed to COLOR_WINDOW, so in the dark
    // theme the background is painted by ourselves (#903). Light leaves it to the class brush as
    // before.
    if message == windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND {
        let palette = dialog_theme::palette_for(window);
        if palette.is_dark {
            use windows::Win32::Foundation::RECT;
            use windows::Win32::Graphics::Gdi::{FillRect, HDC};
            use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
            let hdc = HDC(wparam.0 as *mut _);
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut rect);
                let _ = FillRect(hdc, &rect, dialog_theme::window_brush(true));
            }
            return LRESULT(1);
        }
    }

    // Clean up the burned-in theme (`apply_to_dialog`) together with the window.
    // The state was already cleaned up at `WM_DESTROY` (freed if modeless), so it is not passed to
    // the handler.
    if message == WM_NCDESTROY {
        dialog_theme::release(window);
        // A pending mark of a destroyed window has nobody to decide it. If left, it would carry
        // over to another window that reuses the same handle value.
        take_pending_close(window);
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }

    // Re-apply the app icon of the title bar at the size for the DPI of the destination monitor
    // (#2193). If it were done only once at creation (`register_and_create_window`), a dialog moved
    // from a 150% monitor to a 100% one would stay a blurry picture of 24px shrunk to 16px. It does
    // not depend on borrowing the state, so it is done here before passing to `on_dpi_changed`.
    if message == WM_DPICHANGED {
        let new_dpi = (wparam.0 & 0xFFFF) as u32;
        unsafe { crate::presentation::icon_helper::apply_app_icon(window, new_dpi) };
    }

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if !state_ptr.is_null()
        && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
    {
        // Receive it before `on_message`. If placed after, merely having `on_message` return `Some`
        // skips `on_destroy` and the reclaim of the modeless state (#2334).
        if message == WM_DESTROY {
            return finish_destroy(state, state_ptr, window);
        }

        let res = 'dispatch: {
            if let Some(res) = state.on_message(window, message, wparam, lparam) {
                break 'dispatch Some(res);
            }

            if message == WM_DPICHANGED {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                break 'dispatch Some(state.on_dpi_changed(window, new_dpi, suggested));
            }

            match message {
                WM_COMMAND => {
                    let (id, code) = command_parts(wparam);
                    break 'dispatch Some(state.on_command(window, id, code));
                }
                WM_CLOSE => {
                    break 'dispatch Some(state.on_close(window));
                }
                windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                    if let Some(area_top) = state.button_area_top() {
                        use windows::Win32::Foundation::RECT;
                        use windows::Win32::Graphics::Gdi::{
                            BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint,
                            FillRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, SelectObject,
                        };
                        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
                        // The button row follows the theme palette too (#903). The light palette is
                        // the same COLOR_BTNFACE / COLOR_BTNSHADOW as before, so the look in light
                        // does not change.
                        let palette = dialog_theme::palette_for(window);
                        let mut ps = PAINTSTRUCT::default();
                        let hdc = unsafe { BeginPaint(window, &mut ps) };
                        let mut client_rect = RECT::default();
                        unsafe {
                            let _ = GetClientRect(window, &mut client_rect);
                        }

                        // Fill the button area
                        let button_rect = RECT {
                            left: client_rect.left,
                            top: area_top,
                            right: client_rect.right,
                            bottom: client_rect.bottom,
                        };
                        unsafe {
                            let brush = CreateSolidBrush(palette.button_area_bg);
                            let _ = FillRect(hdc, &button_rect, brush);
                            let _ = DeleteObject(brush.into());
                        }

                        // Draw the separator line
                        let pen = unsafe { CreatePen(PS_SOLID, 1, palette.separator) };
                        let old_pen = unsafe { SelectObject(hdc, pen.into()) };
                        unsafe {
                            let _ = MoveToEx(hdc, client_rect.left, area_top, None);
                            let _ = LineTo(hdc, client_rect.right, area_top);
                            SelectObject(hdc, old_pen);
                            let _ = DeleteObject(pen.into());
                        }

                        unsafe {
                            let _ = EndPaint(window, &ps);
                        };
                        break 'dispatch Some(LRESULT(0));
                    }
                }
                _ => {}
            }
            None
        };

        drain_pending_close(&mut *state, window);

        // The window was destroyed while holding the borrow (the usual way of closing: calling
        // `restore_parent_and_close` from inside `on_command` / `on_close`). The synchronously
        // delivered `WM_DESTROY` failed the `try_borrow_mut` above and fell to `DefWindowProcW`, so
        // nobody has yet run `on_destroy` or the reclaim of the modeless state. Only this frame
        // holds the borrow, so it takes over here. During the processing of `WM_NCDESTROY`
        // `IsWindow` is still true, so it never runs twice in the usual way of closing
        // (`destroying_from_outside_runs_on_destroy_once` pins this).
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            finish_destroy(state, state_ptr, window);
            return res.unwrap_or(LRESULT(0));
        }
        if let Some(res) = res {
            return res;
        }
    } else if message == WM_CLOSE && !state_ptr.is_null() {
        // Another frame is borrowing the state. The default processing of `DefWindowProcW` is
        // `DestroyWindow`, which bypasses the decision of `on_close` and destroys the window, so it
        // is not dropped there. It is handed to `on_close` when the frame holding the borrow
        // returns (#2335).
        set_pending_close(window);
        return LRESULT(0);
    }

    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::dialog_helper::WindowCreateParams;
    use std::cell::RefCell;
    use windows::Win32::UI::WindowsAndMessaging::{
        BN_CLICKED, DestroyWindow, LBN_DBLCLK, LBN_KILLFOCUS, LBN_SELCHANGE, LBN_SETFOCUS,
        SendMessageW, WINDOW_EX_STYLE, WM_COMMAND, WS_POPUP,
    };
    use windows::core::w;

    /// A handler that only records the `WM_COMMAND`s that arrive, as (id, notification code).
    #[derive(Default)]
    struct RecordingHandler {
        received: Vec<(i32, u32)>,
    }

    impl DialogHandler for RecordingHandler {
        fn on_command(&mut self, _window: HWND, id: i32, code: u32) -> LRESULT {
            self.received.push((id, code));
            LRESULT(0)
        }
    }

    /// Sends `WM_COMMAND` to a hidden window running on `dialog_wnd_proc` and returns the
    /// (id, notification code) that `on_command` received.
    ///
    /// It is built with the same [`DialogHelper::register_and_create_window`] as the real thing. If
    /// the test rebuilt `CreateWindowExW` itself, the test would take over the hand-over of the
    /// state pointer at `WM_CREATE`, and it would stay green even if the common route were broken
    /// (the same form as #1667).
    fn dispatch(commands: &[(i32, u32)]) -> Vec<(i32, u32)> {
        let state = Rc::new(RefCell::new(RecordingHandler::default()));
        let state_ptr = Rc::into_raw(state.clone());

        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerDialogHandlerTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<RecordingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("cannot create the verification window");

        for (id, code) in commands {
            let wparam = WPARAM(((*code as usize) << 16) | (*id as u16 as usize));
            unsafe {
                let _ = SendMessageW(window, WM_COMMAND, Some(wparam), None);
            }
        }

        unsafe {
            let _ = DestroyWindow(window);
        }
        // The default of `is_modal` is true, so `WM_DESTROY` does not free the `Rc`. It is given
        // back here.
        let state = unsafe { Rc::from_raw(state_ptr) };
        let received = state.borrow().received.clone();
        drop(state);
        received
    }

    /// **In a modeless window whose `on_create` returned `-1`, the `WM_DESTROY` route reclaims the
    /// state.**
    ///
    /// When Win32 receives `-1` from `WM_CREATE`, it **destroys the window first** and then returns
    /// failure from `CreateWindowExW`. That destruction runs `WM_DESTROY`, and the modeless branch
    /// of [`dialog_wnd_proc`] does `Rc::from_raw` — that is, **a caller that sees the creation
    /// failure no longer owns it**. If the caller, not knowing this, writes "it failed, so I give
    /// it back", that is a double free (pointed out in the PR#2035 review; `job_list_dialog::open`
    /// actually wrote exactly that).
    ///
    /// The observation is done with a `Weak`. Even when the strong count reaches 0, a `Weak` keeps
    /// the allocation alive, so **reading the count after the free is safe** — peeking through a
    /// raw pointer to check is not possible.
    #[test]
    fn a_failed_on_create_reclaims_the_state_of_a_modeless_dialog() {
        struct FailingHandler;
        impl DialogHandler for FailingHandler {
            fn is_modal(&self) -> bool {
                false
            }
            fn on_create(&mut self, _window: HWND) -> LRESULT {
                LRESULT(-1)
            }
        }

        let state = Rc::new(RefCell::new(FailingHandler));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);

        let result = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerFailingCreateTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<FailingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        });

        assert!(
            result.is_err(),
            "`CreateWindowExW` succeeded although `on_create` returned -1. \
             If this premise breaks, the reclaim story below changes along with it"
        );
        assert_eq!(
            ownership.strong_count(),
            0,
            "the modeless `WM_DESTROY` route did not reclaim the state. \
             If the caller thinks \"creation failed = I own it\" and does `Rc::from_raw`, \
             it is a double free"
        );
        // It was already reclaimed, so it is not given back here (giving it back is a double free).
    }

    /// **For modal it is the reverse** — `WM_DESTROY` does not reclaim, and the caller keeps
    /// holding it.
    ///
    /// The same failure sends the ownership in the opposite direction, so a check on the modeless
    /// side alone would let the wrong reading "it is reclaimed either way" pass. They are placed
    /// as a pair.
    #[test]
    fn a_failed_on_create_leaves_the_state_to_the_caller_when_modal() {
        struct FailingModalHandler;
        impl DialogHandler for FailingModalHandler {
            fn on_create(&mut self, _window: HWND) -> LRESULT {
                LRESULT(-1)
            }
        }

        let state = Rc::new(RefCell::new(FailingModalHandler));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);

        let result = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerFailingCreateModalTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<FailingModalHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        });

        assert!(result.is_err());
        assert_eq!(
            ownership.strong_count(),
            1,
            "`WM_DESTROY` reclaimed the state although it is modal. \
             The premise that the caller keeps holding it (the doc of `is_modal`) breaks"
        );
        // As the modal convention says, this place, being the caller, gives it back.
        // SAFETY: A strong reference remains = nobody has reclaimed the share of this raw pointer.
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        assert_eq!(ownership.strong_count(), 0);
    }

    /// `wParam` splits into the id and the notification code. The id uses the whole range of
    /// `u16`, so even at 0x8000 and above the high bit does not leak to the notification code side.
    #[test]
    fn command_parts_splits_id_and_notification_code() {
        assert_eq!(command_parts(WPARAM(0x0001_0065)), (0x65, 1));
        assert_eq!(command_parts(WPARAM(0)), (0, 0));
        assert_eq!(command_parts(WPARAM(0xFFFF_8001)), (0x8001, 0xFFFF));
    }

    /// **The notification code reaches `on_command` without being dropped (#1946).**
    ///
    /// If this fails, an arm for a list that branches on the id alone also runs for `LBN_SETFOCUS`
    /// / `LBN_KILLFOCUS` / `LBN_DBLCLK`, and merely having the focus enter or leave the list
    /// reverts the value being edited to the value of the selected row. **The point is whether the
    /// notifications can be told apart**, so what is measured is not "nothing other than a
    /// selection change arrives" but "the notifications that arrive can be distinguished"
    /// (narrowing is the responsibility of each dialog's arm).
    #[test]
    fn on_command_receives_listbox_notification_code() {
        const ID_LISTBOX: i32 = 101;
        let sent = [
            (ID_LISTBOX, LBN_SELCHANGE),
            (ID_LISTBOX, LBN_SETFOCUS),
            (ID_LISTBOX, LBN_KILLFOCUS),
            (ID_LISTBOX, LBN_DBLCLK),
        ];

        let received = dispatch(&sent);

        assert_eq!(
            received,
            sent.to_vec(),
            "the LISTBOX notification code did not reach on_command (branching on the id alone runs the same arm for focus changes as for selection changes)"
        );
    }

    /// The previous route for buttons and menus does not change. Both `BN_CLICKED` and menus have
    /// notification code 0, and an arm that looks at the id alone keeps working as it is.
    #[test]
    fn on_command_keeps_button_and_menu_dispatch() {
        const ID_OK: i32 = 1;
        const ID_MENU_ITEM: i32 = 40001;
        let sent = [(ID_OK, BN_CLICKED), (ID_MENU_ITEM, 0)];

        let received = dispatch(&sent);

        assert_eq!(received, sent.to_vec());
    }

    /// A handler that closes from inside `on_command` (the × goes to the default `on_close`) and
    /// counts the calls of `on_destroy`.
    ///
    /// Most dialogs close in this form and hold the cleanup of fonts, icons and timers in
    /// `on_destroy`.
    struct ClosingHandler {
        destroyed: Rc<std::cell::Cell<u32>>,
        modal: bool,
        /// Returns `Some` for `WM_DESTROY` / `WM_NCDESTROY` in `on_message` (#2334).
        swallow_destroy: bool,
        /// How many times `on_message` received `WM_DESTROY` / `WM_NCDESTROY` (not arriving is the
        /// contract).
        destroy_messages_seen: Rc<std::cell::Cell<u32>>,
    }

    impl DialogHandler for ClosingHandler {
        fn is_modal(&self) -> bool {
            self.modal
        }
        fn on_command(&mut self, window: HWND, _id: i32, _code: u32) -> LRESULT {
            DialogHelper::restore_parent_and_close(window);
            LRESULT(0)
        }
        fn on_destroy(&mut self, _window: HWND) -> LRESULT {
            self.destroyed.set(self.destroyed.get() + 1);
            LRESULT(0)
        }
        fn on_message(
            &mut self,
            _window: HWND,
            message: u32,
            _wparam: WPARAM,
            _lparam: LPARAM,
        ) -> Option<LRESULT> {
            use windows::Win32::UI::WindowsAndMessaging::{WM_DESTROY, WM_NCDESTROY};
            if !matches!(message, WM_DESTROY | WM_NCDESTROY) {
                return None;
            }
            self.destroy_messages_seen
                .set(self.destroy_messages_seen.get() + 1);
            self.swallow_destroy.then_some(LRESULT(0))
        }
    }

    /// Builds a window for verification by the same route as the real thing, applies the way of
    /// closing `close`, and returns (the number of `on_destroy` calls, whether the window is alive
    /// after closing, the strong count of the state).
    ///
    /// For modal, the caller's share is given back here (the strong count after giving back is
    /// correctly 0, so the number to return is read **before** giving back). For modeless the
    /// window side should have reclaimed it, so nothing is given back.
    fn close_with(modal: bool, close: impl FnOnce(HWND)) -> (u32, bool, usize) {
        let (destroyed, alive, strong, _) = close_handler_with(modal, false, close);
        (destroyed, alive, strong)
    }

    /// [`close_with`] plus whether `on_message` intercepts the destruction messages.
    /// The fourth value is how many times `on_message` received `WM_DESTROY` / `WM_NCDESTROY`.
    fn close_handler_with(
        modal: bool,
        swallow_destroy: bool,
        close: impl FnOnce(HWND),
    ) -> (u32, bool, usize, u32) {
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        let destroyed = Rc::new(std::cell::Cell::new(0));
        let destroy_messages_seen = Rc::new(std::cell::Cell::new(0));
        let state = Rc::new(RefCell::new(ClosingHandler {
            destroyed: destroyed.clone(),
            modal,
            swallow_destroy,
            destroy_messages_seen: destroy_messages_seen.clone(),
        }));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);
        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerClosingHandlerTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<ClosingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("cannot create the verification window");

        close(window);

        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        let strong = ownership.strong_count();
        if modal {
            // SAFETY: As the modal convention says, the share of this place, being the caller,
            // remains (if the window had reclaimed it, the assertions of each test would fail with
            // `strong == 0`. Adding a condition here to skip the give-back would hide that
            // regression).
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
        (destroyed.get(), alive, strong, destroy_messages_seen.get())
    }

    fn send_ok(window: HWND) {
        unsafe {
            let _ = SendMessageW(window, WM_COMMAND, Some(WPARAM(1)), None);
        }
    }

    /// **Even when closed from inside `on_command`, `on_destroy` runs exactly once.**
    ///
    /// The `WM_DESTROY` that `DestroyWindow` of `restore_parent_and_close` sends synchronously
    /// fails `try_borrow_mut`, because the frame calling `on_command` is borrowing the state, and
    /// falls to `DefWindowProcW`. It used to end there, and every time a dialog was closed with OK
    /// / Enter / Esc the cleanup of `on_destroy` (the font rebuilt on a DPI change, the icon of the
    /// overwrite confirmation, the timer of the job list) leaked.
    #[test]
    fn closing_from_on_command_runs_on_destroy_once() {
        let (destroyed, alive, strong) = close_with(true, send_ok);
        assert!(!alive, "premise: the window is destroyed inside on_command");
        assert_eq!(
            strong, 1,
            "the window reclaimed the modal's share (the Rc::from_raw of show() becomes a double free)"
        );
        assert_eq!(
            destroyed, 1,
            "closed from inside on_command but on_destroy did not run exactly once (0 leaks the cleanup, 2 is a double free)"
        );
    }

    /// The default `on_close` (× / Alt+F4) closes in the same form.
    #[test]
    fn closing_from_default_on_close_runs_on_destroy_once() {
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        let (destroyed, alive, strong) = close_with(true, |window| unsafe {
            let _ = SendMessageW(window, WM_CLOSE, None, None);
        });
        assert!(!alive);
        assert_eq!(
            destroyed, 1,
            "closed with the default on_close but on_destroy did not run exactly once"
        );
        assert_eq!(strong, 1, "the window reclaimed the modal's share");
    }

    /// The previous route that destroys from outside the borrow is received by the `WM_DESTROY`
    /// entry. It must not overlap with the take-over route and must stay at one.
    #[test]
    fn destroying_from_outside_runs_on_destroy_once() {
        let (destroyed, alive, strong) = close_with(true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(strong, 1, "the window reclaimed the modal's share");
    }

    /// **When a modeless dialog is closed from inside `on_command`, the window's share is
    /// reclaimed.**
    ///
    /// The reclaim is the job of the `WM_DESTROY` entry, so it was missed together with
    /// `on_destroy` — every time the job list was closed with the close button, the whole state
    /// leaked.
    #[test]
    fn closing_a_modeless_dialog_from_on_command_reclaims_its_state() {
        let (destroyed, alive, strong) = close_with(false, send_ok);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(
            strong, 0,
            "the modeless window did not give up its own share (the window is gone, so nobody can reclaim it)"
        );
    }

    fn destroy_from_outside(window: HWND) {
        unsafe {
            let _ = DestroyWindow(window);
        }
    }

    /// **Even when `on_message` returns `Some` for `WM_DESTROY`, `on_destroy` runs exactly once.**
    ///
    /// It used to call `on_message` first and return there on `Some`, so it never reached the
    /// cleanup of `WM_DESTROY` (`finish_destroy`) (#2334).
    #[test]
    fn swallowing_wm_destroy_in_on_message_still_runs_on_destroy() {
        let (destroyed, alive, strong, _) = close_handler_with(true, true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(
            destroyed, 1,
            "if on_message intercepts WM_DESTROY, on_destroy does not run"
        );
        assert_eq!(strong, 1, "the window reclaimed the modal's share");
    }

    /// For modeless, the same interception also skipped the reclaim of the window's share (the
    /// whole state leaks).
    #[test]
    fn swallowing_wm_destroy_in_on_message_still_reclaims_a_modeless_dialog() {
        let (destroyed, alive, strong, _) = close_handler_with(false, true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(
            strong, 0,
            "if on_message intercepts WM_DESTROY, the modeless window does not give up its share"
        );
    }

    /// **Neither `WM_DESTROY` nor `WM_NCDESTROY` reaches `on_message`** (the contract of the doc).
    ///
    /// Only a modal keeps the state alive until `WM_NCDESTROY` (a modeless one sets
    /// `GWLP_USERDATA` to 0 at `WM_DESTROY`), so this is measured with a modal. If `WM_NCDESTROY`
    /// were passed, merely returning `Some` would skip the default processing (`DefWindowProcW`).
    #[test]
    fn on_message_receives_neither_destroy_message() {
        let (destroyed, _, _, seen) = close_handler_with(true, true, destroy_from_outside);
        assert_eq!(destroyed, 1);
        assert_eq!(
            seen, 0,
            "WM_DESTROY / WM_NCDESTROY were passed to on_message"
        );
    }

    /// A handler that receives `WM_CLOSE` to itself inside a handler that is borrowing the state
    /// and counts the calls of `on_close` (#2335). The form in which `WM_CLOSE` arrives inside a
    /// nested loop is made with a synchronous send.
    struct CloseWhileBorrowedHandler {
        opts: CloseWhileBorrowedOpts,
        close_calls: Rc<std::cell::Cell<u32>>,
        /// How many times `on_message` received `WM_CLOSE`.
        close_messages_seen: Rc<std::cell::Cell<u32>>,
        destroyed: Rc<std::cell::Cell<u32>>,
        /// Whether the window was still alive right after receiving `WM_CLOSE` inside `on_command`.
        alive_after_close: Rc<std::cell::Cell<bool>>,
    }

    #[derive(Clone, Copy, Default)]
    struct CloseWhileBorrowedOpts {
        /// `on_close` does not destroy the window (the same decision as the × of the progress
        /// dialog, #2037).
        keep_open_on_close: bool,
        /// After receiving `WM_CLOSE`, `on_command` itself closes the window.
        close_in_command: bool,
        /// How many `WM_CLOSE`s are sent inside `on_command` (0 is treated as 1).
        sends_in_command: u32,
        /// Receives one more `WM_CLOSE` inside the first `on_close`.
        resend_in_first_on_close: bool,
        /// `on_message` intercepts `WM_CLOSE` by returning `Some`.
        intercept_in_on_message: bool,
        /// Receives `WM_CLOSE` inside `on_create` rather than `on_command`.
        send_in_create: bool,
    }

    fn send_close(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        unsafe {
            let _ = SendMessageW(window, WM_CLOSE, None, None);
        }
    }

    impl DialogHandler for CloseWhileBorrowedHandler {
        fn on_create(&mut self, window: HWND) -> LRESULT {
            if self.opts.send_in_create {
                send_close(window);
            }
            LRESULT(0)
        }
        fn on_command(&mut self, window: HWND, _id: i32, _code: u32) -> LRESULT {
            use windows::Win32::UI::WindowsAndMessaging::IsWindow;
            for _ in 0..self.opts.sends_in_command.max(1) {
                send_close(window);
            }
            // Before the fix the window was destroyed here, and the handler that returned went on
            // processing against a window that does not exist. The assertion is done in the test
            // body (a panic across the window procedure becomes an abort).
            self.alive_after_close
                .set(unsafe { IsWindow(Some(window)) }.as_bool());
            if self.opts.close_in_command {
                DialogHelper::restore_parent_and_close(window);
            }
            LRESULT(0)
        }
        fn on_close(&mut self, window: HWND) -> LRESULT {
            self.close_calls.set(self.close_calls.get() + 1);
            if self.opts.resend_in_first_on_close && self.close_calls.get() == 1 {
                send_close(window);
            }
            if !self.opts.keep_open_on_close {
                DialogHelper::restore_parent_and_close(window);
            }
            LRESULT(0)
        }
        fn on_destroy(&mut self, _window: HWND) -> LRESULT {
            self.destroyed.set(self.destroyed.get() + 1);
            LRESULT(0)
        }
        fn on_message(
            &mut self,
            _window: HWND,
            message: u32,
            _wparam: WPARAM,
            _lparam: LPARAM,
        ) -> Option<LRESULT> {
            use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
            if message != WM_CLOSE {
                return None;
            }
            self.close_messages_seen
                .set(self.close_messages_seen.get() + 1);
            self.opts.intercept_in_on_message.then_some(LRESULT(0))
        }
    }

    /// The observed values of [`close_while_borrowed`].
    struct CloseWhileBorrowed {
        close_calls: u32,
        close_messages_seen: u32,
        destroyed: u32,
        /// Whether the window was alive right after receiving `WM_CLOSE` inside `on_command`.
        alive_during_command: bool,
        /// Whether the window is alive after the driving is done.
        alive: bool,
        /// Whether the pending mark remains.
        pending: bool,
    }

    /// Builds and drives a window for verification and returns the observed values. With
    /// `send_in_create` it drains this thread's queue after creation, otherwise it sends
    /// `on_command` once. If the window is alive, it is destroyed from outside at the end.
    fn close_while_borrowed(opts: CloseWhileBorrowedOpts) -> CloseWhileBorrowed {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW,
        };

        let close_calls = Rc::new(std::cell::Cell::new(0));
        let close_messages_seen = Rc::new(std::cell::Cell::new(0));
        let destroyed = Rc::new(std::cell::Cell::new(0));
        let alive_after_close = Rc::new(std::cell::Cell::new(false));
        let state = Rc::new(RefCell::new(CloseWhileBorrowedHandler {
            opts,
            close_calls: close_calls.clone(),
            close_messages_seen: close_messages_seen.clone(),
            destroyed: destroyed.clone(),
            alive_after_close: alive_after_close.clone(),
        }));
        let state_ptr = Rc::into_raw(state);
        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerCloseWhileBorrowedTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<CloseWhileBorrowedHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("cannot create the verification window");

        if opts.send_in_create {
            // At the point creation is done, the pending one must not yet have gone to `on_close`.
            alive_after_close.set(close_calls.get() == 0);
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, Some(window), 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
        } else {
            send_ok(window);
        }

        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        let pending = PENDING_CLOSE.with(|p| p.borrow().contains(&(window.0 as isize)));
        // The cleanup `destroy_from_outside` also counts `on_destroy`, so read before it.
        let observed = CloseWhileBorrowed {
            close_calls: close_calls.get(),
            close_messages_seen: close_messages_seen.get(),
            destroyed: destroyed.get(),
            alive_during_command: alive_after_close.get(),
            alive,
            pending,
        };
        if alive {
            destroy_from_outside(window);
        }
        // SAFETY: The default `is_modal` is true, so the share of this place, being the caller,
        // remains.
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        observed
    }

    /// **A `WM_CLOSE` that arrives during a borrow lets `on_close` decide without destroying the
    /// window (#2335).**
    ///
    /// It used to fail the borrow and fall to `DefWindowProcW`, and the window was destroyed by the
    /// `DestroyWindow` of the default processing — even for a dialog whose `on_close` decided "the
    /// × does not destroy it".
    #[test]
    fn close_while_borrowed_defers_to_on_close() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            ..Default::default()
        });
        assert!(
            r.alive_during_command,
            "the window was destroyed during on_command by a WM_CLOSE that arrived during the borrow"
        );
        assert!(
            r.alive,
            "on_close decided not to destroy the window, but a WM_CLOSE during the borrow destroyed it"
        );
        assert_eq!(
            r.close_calls, 1,
            "the WM_CLOSE that arrived during the borrow was not handed to on_close after the borrow was released"
        );
        assert_eq!(r.destroyed, 0);
        assert!(
            !r.pending,
            "the pending mark remains even after handing to on_close"
        );
    }

    /// With an `on_close` that closes the window by default, it closes the moment the borrow is
    /// released, and the cleanup runs exactly once.
    #[test]
    fn close_while_borrowed_with_closing_on_close_destroys_once() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts::default());
        assert!(
            r.alive_during_command,
            "the window was destroyed during on_command by a WM_CLOSE that arrived during the borrow"
        );
        assert!(
            !r.alive,
            "on_close decided to close, but the window remains"
        );
        assert_eq!(r.close_calls, 1);
        assert_eq!(
            r.destroyed, 1,
            "closed by the pending on_close but on_destroy did not run exactly once"
        );
        assert!(!r.pending);
    }

    /// If the borrowing handler itself closed the window, the pending mark is discarded.
    /// `on_close` is not called on a destroyed window, and the pending mark is not carried over
    /// to another window that reuses the same handle value.
    #[test]
    fn pending_close_is_dropped_when_the_borrowing_handler_destroys_the_window() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            close_in_command: true,
            ..Default::default()
        });
        assert!(r.alive_during_command);
        assert!(
            !r.alive,
            "premise: the window is destroyed inside on_command"
        );
        assert_eq!(
            r.close_calls, 0,
            "the pending on_close was called on a destroyed window"
        );
        assert_eq!(r.destroyed, 1);
        assert!(
            !r.pending,
            "the pending mark of a destroyed window remains (it is carried over by handle reuse)"
        );
    }

    /// However many arrive during one borrow, `on_close` is combined into one call (the promise of
    /// the doc of `on_close`).
    #[test]
    fn several_closes_during_one_borrow_reach_on_close_once() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            sends_in_command: 3,
            ..Default::default()
        });
        assert!(r.alive);
        assert_eq!(
            r.close_calls, 1,
            "the WM_CLOSEs that arrived during one borrow were not combined into one"
        );
        assert!(!r.pending);
    }

    /// One that arrives anew inside the pending `on_close` is handled one more time (it is not
    /// missed).
    #[test]
    fn a_close_arriving_during_the_deferred_on_close_is_handled_too() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            resend_in_first_on_close: true,
            ..Default::default()
        });
        assert!(r.alive);
        assert_eq!(
            r.close_calls, 2,
            "the WM_CLOSE that arrived during the pending on_close was missed"
        );
        assert!(
            !r.pending,
            "the pending mark for the one that arrived during the pending on_close remains"
        );
    }

    /// **In a dialog where `on_message` intercepts `WM_CLOSE`, the pending ones are received there
    /// too.**
    ///
    /// If only `on_close` were called on the pending route, the decision of `on_message`, which
    /// works for a normal `WM_CLOSE`, would be bypassed only for the ones that arrived during a
    /// borrow (a bypass of the same form as #2335).
    #[test]
    fn a_deferred_close_goes_through_on_message_first() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            intercept_in_on_message: true,
            ..Default::default()
        });
        assert_eq!(
            r.close_messages_seen, 1,
            "the pending WM_CLOSE did not go through on_message"
        );
        assert_eq!(
            r.close_calls, 0,
            "the WM_CLOSE that on_message intercepted was handed to on_close only on the pending route"
        );
        assert!(r.alive);
        assert!(!r.pending);
    }

    /// A `WM_CLOSE` that arrives inside `on_create` is not handed to `on_close` for a window that
    /// is still being created, but arrives once as a normal `WM_CLOSE` after creation is done (if
    /// it were handed over along with the next unrelated message that could borrow, `on_close`
    /// would run at an unexpected time).
    #[test]
    fn a_close_during_on_create_is_handled_after_creation() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            send_in_create: true,
            ..Default::default()
        });
        assert!(
            r.alive_during_command,
            "on_close was called in the middle of creation (during the on_create borrow)"
        );
        assert_eq!(
            r.close_calls, 1,
            "the WM_CLOSE that arrived inside on_create did not reach on_close after creation"
        );
        assert!(r.alive);
        assert!(
            !r.pending,
            "the pending mark of the WM_CLOSE that arrived inside on_create remains"
        );
    }
}
