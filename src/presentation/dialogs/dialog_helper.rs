use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect,
    IsDialogMessageW, IsWindow, MSG, STM_SETICON, SendMessageW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_SETFONT, WS_CHILD, WS_VISIBLE,
};
use windows::core::PCWSTR;

use super::modal_parent;

pub const BUTTON_WIDTH: i32 = 96;
pub const BUTTON_HEIGHT: i32 = 30;
pub const BUTTON_GAP: i32 = 12;
pub const MARGIN_RIGHT: i32 = 12;

/// The top-left of a window with top-left `origin` and size `width`×`height`, shifted to fit inside
/// `work` (#1537).
///
/// If it already fits it is not moved. A window larger than `work` **aligns its top-left** — if the
/// bottom or right edge were aligned instead, the title bar would go off screen and the window
/// could not be grabbed and moved.
fn fit_into_work_area(origin: (i32, i32), width: i32, height: i32, work: &RECT) -> (i32, i32) {
    let (x, y) = origin;
    (
        x.min(work.right - width).max(work.left),
        y.min(work.bottom - height).max(work.top),
    )
}

/// The styles used for creation. **In tests the window is neither shown on screen nor placed
/// topmost** (#2682).
///
/// `cargo test` runs in the background and must not put windows on the user's screen. Tests often
/// open a dialog without a parent (`HWND::default()`), and without a parent rectangle
/// [`DialogHelper::center_in_parent`] returns a position centered on the origin, so a `WS_VISIBLE`
/// window shows only a quarter of itself at the top-left of the screen (measured: the countdown of
/// the completion action appeared 10 times in one full run, with `WS_EX_TOPMOST`). Instead of
/// making each test drop the flags, they are dropped here, where dialog creation passes through.
///
/// Only the **creation-time styles** are affected. Routes that show the window after creation with
/// `ShowWindow` / `SWP_SHOWWINDOW` (such as `reveal` of the progress dialog) do not pass through
/// here, so a test that calls them on a live window does appear on screen. Also, when the window is
/// created invisible, the show and activation at creation (`WM_SHOWWINDOW` / `WM_ACTIVATE` /
/// `WM_SETFOCUS`) do not happen — the handling of sent messages and `EnableWindow` does not change,
/// but a test of a route that relies on activation is not in the same state as the product.
#[cfg(test)]
fn creation_styles(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    (style & !WS_VISIBLE, ex_style & !WS_EX_TOPMOST)
}

#[cfg(not(test))]
fn creation_styles(
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    (style, ex_style)
}

pub fn scale_to_dpi(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub struct DialogHelper;

pub struct WindowCreateParams<'a> {
    pub parent: HWND,
    pub class_name: PCWSTR,
    pub title: &'a str,
    pub width: i32,
    pub height: i32,
    pub style: WINDOW_STYLE,
    pub ex_style: WINDOW_EX_STYLE,
    pub wnd_proc:
        unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> windows::Win32::Foundation::LRESULT,
    pub state_ptr: *mut core::ffi::c_void,
    /// The DPI used for the DPI-aware window size calculation.
    /// If 0, the non-DPI-aware `AdjustWindowRectEx` is used (backward compatibility).
    pub dpi: u32,
}

impl DialogHelper {
    /// Calculates the coordinates for centering on the parent window.
    ///
    /// If the centered result **sticks out of the work area of the parent's monitor, it is shifted
    /// inward** (#1537). A dialog taller than its parent (such as the user-command edit dialog
    /// opened from the settings dialog), if simply centered, has its top edge go off screen and
    /// the title bar can no longer be grabbed.
    pub fn center_in_parent(parent: HWND, width: i32, height: i32) -> (i32, i32) {
        let mut rect = RECT::default();
        let has_parent_rect = unsafe { GetWindowRect(parent, &mut rect) }.is_ok();
        let p_width = rect.right - rect.left;
        let p_height = rect.bottom - rect.top;

        let centered = (
            rect.left + (p_width - width) / 2,
            rect.top + (p_height - height) / 2,
        );
        // With no parent (no rectangle available) it is as before. There is no clue for which
        // monitor to shift toward.
        if !has_parent_rect {
            return centered;
        }
        match Self::work_area_of(parent) {
            Some(work) => fit_into_work_area(centered, width, height, &work),
            None => centered,
        }
    }

    /// The work area (in screen coordinates) of the monitor that `window` is on.
    fn work_area_of(window: HWND) -> Option<RECT> {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };

        unsafe {
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info)
                .as_bool()
                .then_some(info.rcWork)
        }
    }

    /// Calculates, from the window style and extended style, the window size that secures the
    /// client area. If `dpi` is 0, the non-DPI-aware `AdjustWindowRectEx` is used.
    pub fn calculate_window_size(
        client_width: i32,
        client_height: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        dpi: u32,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        unsafe {
            if dpi > 0 {
                let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
            } else {
                let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
            }
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// Registers and creates the dialog window.
    pub fn register_and_create_window(params: WindowCreateParams) -> anyhow::Result<HWND> {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, GetSystemMetrics, IDC_ARROW, LoadCursorW, RegisterClassW, SM_CXICON,
            WNDCLASSW,
        };

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-cursor-failed",
                        message = e.to_string()
                    ))
                })?,
                hInstance: instance.into(),
                lpszClassName: params.class_name,
                lpfnWndProc: Some(params.wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                // The app icon of the title bar (#2193). `WNDCLASSW` has no `hIconSm`, but if
                // `hIcon` comes from a resource (`LR_SHARED`), the OS looks up the small icon
                // from the same resource. The class is registered only once, at the first
                // dialog, so this is the system DPI size. Re-applying at the dialog's own DPI is
                // `apply_app_icon` right after creation. If it cannot be loaded, NULL = the OS
                // default application icon.
                hIcon: crate::presentation::icon_helper::app_icon(GetSystemMetrics(SM_CXICON))
                    .unwrap_or_default(),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let (real_width, real_height) = Self::calculate_window_size(
                params.width,
                params.height,
                params.style,
                params.ex_style,
                params.dpi,
            );
            let (x, y) = Self::center_in_parent(params.parent, real_width, real_height);

            let title_wide = to_pcwstr(params.title);
            let (style, ex_style) = creation_styles(params.style, params.ex_style);

            let hwnd = CreateWindowExW(
                ex_style,
                params.class_name,
                PCWSTR(title_wide.as_ptr()),
                style,
                x,
                y,
                real_width,
                real_height,
                Some(params.parent),
                None,
                Some(instance.into()),
                Some(params.state_ptr),
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;

            // The class icon is the system DPI size. It would look blurry in the title bar of a
            // dialog opened on a secondary monitor (a different DPI), so, as for the main window,
            // it is re-applied at the dialog's DPI (#2193). `dpi == 0` is the old non-DPI-aware
            // route, so the class icon stays.
            if params.dpi > 0 {
                crate::presentation::icon_helper::apply_app_icon(hwnd, params.dpi);
            }

            Ok(hwnd)
        }
    }

    /// Restores the state of the parent window and closes the dialog.
    ///
    /// The parent is restored **only when this one was the last** (#1973). If an outer modal still
    /// holds the same parent, the parent stays disabled — the decision belongs to
    /// [`modal_parent::release`].
    ///
    /// The order is fixed as "restore, then destroy". If `DestroyWindow` is called while a disabled
    /// owner is left, activation jumps to a window of another application instead of the parent.
    pub fn restore_parent_and_close(window: HWND) {
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::GetParent;

        unsafe {
            let parent = GetParent(window);
            if let Ok(p) = parent {
                // The return value is "whether the focus may move to the parent". If it is still
                // disabled, the focus is not moved.
                if modal_parent::release(p, window) {
                    let _ = SetFocus(Some(p));
                }
            }
            let _ = DestroyWindow(window);
        }
    }

    /// Creates a STATIC control that shows a system icon.
    ///
    /// Pass a system icon identifier such as `IDI_WARNING` / `IDI_QUESTION` as `icon_id`.
    /// The control is placed at the top-left of the dialog (x=12, y=12, already scaled by dpi).
    /// The icon size is based on `GetSystemMetricsForDpi(SM_CXICON, dpi)`.
    /// Returns (control HWND, icon size in px).
    pub fn create_icon_control(
        window: HWND,
        icon_id: PCWSTR,
        dpi: u32,
    ) -> anyhow::Result<(HWND, i32)> {
        use windows::Win32::System::SystemServices::SS_ICON;
        use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
        use windows::Win32::UI::WindowsAndMessaging::{
            CopyImage, HICON, IMAGE_ICON, LR_COPYDELETEORG, LR_SHARED, LoadImageW, SM_CXICON,
        };

        use super::control_builder::ControlBuilder;

        unsafe {
            let icon_size = GetSystemMetricsForDpi(SM_CXICON, dpi);
            let pos = 12 * dpi as i32 / 96;

            // LoadImageW loads the icon at an explicit size matched to the DPI of the current
            // monitor. LoadIconW returns a size fixed to the system DPI (the primary monitor), so
            // with different DPIs in a multi-monitor environment the icon size does not match
            // the layout.
            // Load the system icon with LR_SHARED (the size is the system default)
            let shared_handle =
                LoadImageW(None, icon_id, IMAGE_ICON, 0, 0, LR_SHARED).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-icon-failed",
                        message = e.to_string()
                    ))
                })?;
            // Resize to the specified size with CopyImage (LR_COPYDELETEORG releases the original
            // handle)
            let icon_handle = CopyImage(
                shared_handle,
                IMAGE_ICON,
                icon_size,
                icon_size,
                LR_COPYDELETEORG,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-load-icon-failed",
                    message = e.to_string()
                ))
            })?;
            let hicon = HICON(icon_handle.0);

            let ctrl = ControlBuilder::new(window, dpi)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_ICON.0))
                .rect_raw(pos, pos, icon_size, icon_size)
                .build()?;

            SendMessageW(ctrl, STM_SETICON, Some(WPARAM(hicon.0 as usize)), None);

            Ok((ctrl, icon_size))
        }
    }

    /// Calculates the list of X coordinates of right-aligned buttons from the dialog width and the
    /// number of buttons.
    ///
    /// Returns a Vec that holds the top-left X coordinate of each button, starting from the
    /// leftmost button. The button width, gap and right margin are scaled by `dpi` (passing 96
    /// means no scaling).
    pub fn calc_right_aligned_buttons(dialog_width: i32, button_count: i32, dpi: u32) -> Vec<i32> {
        let s = |v: i32| v * dpi as i32 / 96;
        (0..button_count)
            .map(|i| {
                let k = button_count - i; // rank from the right edge (1 = rightmost)
                dialog_width - s(MARGIN_RIGHT) - k * s(BUTTON_WIDTH) - (k - 1) * s(BUTTON_GAP)
            })
            .collect()
    }

    /// Like [`Self::calc_right_aligned_buttons`], for buttons of different `widths` (at 96 DPI),
    /// given from the leftmost (#2988). A dialog whose buttons need more than [`BUTTON_WIDTH`] in
    /// some catalog gives each of them only what its text asks for.
    pub fn right_aligned_button_xs(dialog_width: i32, widths: &[i32], dpi: u32) -> Vec<i32> {
        let s = |v: i32| v * dpi as i32 / 96;
        let mut x = dialog_width - s(MARGIN_RIGHT);
        let mut xs: Vec<i32> = widths
            .iter()
            .rev()
            .map(|&width| {
                x -= s(width);
                let left = x;
                x -= s(BUTTON_GAP);
                left
            })
            .collect();
        xs.reverse();
        xs
    }

    /// Creates the OK/Cancel buttons.
    ///
    /// The button width and height are scaled by `dpi` (passing 96 means no scaling).
    ///
    /// Both buttons take part in the Tab cycle. The cycling of `IsDialogMessageW`
    /// (`run_modal_loop`) only covers the controls that `GetNextDlgTabItem` picks up, i.e. those
    /// with `WS_TABSTOP`, so if the bit is lost the keyboard alone can no longer choose
    /// confirm/cancel (#1665). The bit is set from the class by
    /// [`ControlBuilder`](super::control_builder::ControlBuilder) (#1682).
    ///
    /// With the arrow keys the two move back and forth as one group (Cancel declares
    /// [`GroupMember::Button`](super::control_builder::GroupMember::Button)).
    /// **The OK side closing the group has another role too** — when a radio group comes at the end
    /// of the dialog, unless it is closed here the group extends past the container before it all
    /// the way to OK (measured in #1697).
    pub fn create_ok_cancel_buttons(
        window: HWND,
        ok_x: i32,
        ok_y: i32,
        cancel_x: i32,
        cancel_y: i32,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<()> {
        use crate::presentation::constants::id;
        use windows::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON;

        use super::control_builder::{ControlBuilder, GroupMember};

        let btn_w = BUTTON_WIDTH * dpi as i32 / 96;
        let btn_h = BUTTON_HEIGHT * dpi as i32 / 96;

        ControlBuilder::new(window, dpi)
            .class(windows::core::w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(ok_x, ok_y, btn_w, btn_h)
            .id(id::ID_OK)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(windows::core::w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(cancel_x, cancel_y, btn_w, btn_h)
            .id(id::ID_CANCEL)
            .build()?;

        Self::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);

        Ok(())
    }

    /// Stores the state pointer at WM_CREATE.
    pub fn store_state_ptr(window: HWND, lparam: LPARAM) -> *const core::ffi::c_void {
        use windows::Win32::UI::WindowsAndMessaging::{
            CREATESTRUCTW, GWLP_USERDATA, SetWindowLongPtrW,
        };
        unsafe {
            let create_struct = lparam.0 as *mut CREATESTRUCTW;
            let state_ptr = (*create_struct).lpCreateParams;
            SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
            state_ptr
        }
    }

    /// Gets the state pointer from the window.
    pub fn get_state_ptr<T>(window: HWND) -> *const std::cell::RefCell<T> {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const std::cell::RefCell<T> }
    }

    /// Clears the state pointer to 0.
    ///
    /// Call this after freeing a modeless dialog at `WM_DESTROY`, so that no freed pointer is left
    /// in `GWLP_USERDATA`. The following `WM_NCDESTROY` reads 0 and is rejected by the null check,
    /// so it does not touch freed memory.
    ///
    /// If the window is destroyed inside a handler that is borrowing the state, the freeing happens
    /// at the end of that frame (`handler::finish_destroy`), after `WM_NCDESTROY`, and this is a
    /// no-op (the window is already gone, so no reader is left).
    pub fn clear_state_ptr(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, SetWindowLongPtrW};
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        }
    }

    /// Runs the modal message loop.
    ///
    /// The disabling of the parent is kept as a **set of the dialogs holding it** (#1973). Even if
    /// the inner one leaves while they are stacked, the parent stays disabled as long as the outer
    /// one still holds it.
    pub fn run_modal_loop(parent: HWND, handle: HWND) {
        unsafe {
            // Disable the parent window (it is actually disabled only for the first one)
            modal_parent::hold(parent, handle);

            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                // IsDialogMessage handles TAB/Shift+TAB focus movement, ESC and Enter
                if !IsDialogMessageW(handle, &message).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }

                // Leave the loop once the window is destroyed
                if !IsWindow(Some(handle)).as_bool() {
                    break;
                }
            }

            // Cleanup for the routes that closed without passing through
            // `restore_parent_and_close` (a `WM_CLOSE` that breaks together with the parent, a
            // `DestroyWindow` of its own). If it did pass through, this is the second time for the
            // same dialog, so it is no longer in the set and nothing happens.
            let _ = modal_parent::release(parent, handle);
        }
    }

    /// Applies the font to the specified group of control IDs.
    pub fn apply_font_to_controls(hwnd: HWND, ids: &[i32], h_font: HFONT) {
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;

        for &id in ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
                    let _ = SendMessageW(
                        ctrl,
                        WM_SETFONT,
                        Some(windows::Win32::Foundation::WPARAM(h_font.0 as usize)),
                        Some(windows::Win32::Foundation::LPARAM(1)),
                    );
                }
            }
        }
    }

    /// Creates the dialog font for the specified DPI (type ramp Body 14px).
    ///
    /// The user-configured font is not honored; the type ramp default (Segoe UI Variable Text, or
    /// Segoe UI when it is missing) is used (following the previous behavior). The caller is
    /// responsible for releasing the font with `DeleteObject` when it is no longer needed.
    pub fn create_dialog_font(dpi: u32) -> Option<HFONT> {
        use crate::presentation::theme::{TextStyle, typography};
        let font = typography::create_font(TextStyle::Body, dpi, None, None);
        if font.is_invalid() { None } else { Some(font) }
    }

    /// Shows an error message box.
    pub fn show_error_message(parent: HWND, title: &str, message: &str) {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    /// Shows a completion message box.
    ///
    /// It is separate from [`show_error_message`](Self::show_error_message) because that one shows
    /// `MB_ICONERROR` — if a success notice carried the error icon, it would say "it failed"
    /// before it is even read.
    pub fn show_info_message(parent: HWND, title: &str, message: &str) {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    /// Shows a Yes/No confirmation message box. Returns true if "Yes" is pressed.
    ///
    /// Use it right before an **operation that cannot be undone**, such as accepting an unknown
    /// host key or certificate (TOFU, first use) or deleting a saved connection. The default is
    /// "Yes" (`MB_DEFBUTTON2` is not specified). When what is asked contradicts what was recorded
    /// or hints at an attack, use
    /// [`confirm_yes_no_default_no`](Self::confirm_yes_no_default_no) instead.
    pub fn confirm_yes_no(parent: HWND, title: &str, message: &str) -> bool {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        let result = unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_YESNO | MB_ICONWARNING,
            )
        };
        result == IDYES
    }

    /// Same as [`confirm_yes_no`](Self::confirm_yes_no), but the default button is "No"
    /// (`MB_DEFBUTTON2`), so that a stray Enter does not approve. For confirmations that put
    /// something the user may not have intended at stake (e.g. importing settings that run
    /// programs, #3217, a host key or certificate that differs from the recorded one, #3222, or
    /// one that is unregistered while the trust records could not be read, #3277).
    ///
    /// `MessageBoxW` is written in this body rather than shared through a helper: the modal-borrow
    /// scanner (`tests/modal_dialog_borrow_test.rs`) takes a function as an OS-modal origin only
    /// when the call is in its own body.
    pub fn confirm_yes_no_default_no(parent: HWND, title: &str, message: &str) -> bool {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        let result = unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        result == IDYES
    }

    /// Shows the sign-in confirmation dialog. Returns true on OK.
    pub fn show_login_confirm(parent: HWND, service_name: &str) -> bool {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{
            IDOK, MB_ICONQUESTION, MB_OKCANCEL, MessageBoxW,
        };

        let title = crate::fl!("login-confirm-title");
        let message = crate::fl!("login-confirm-message", service = service_name);

        let title_wide = to_pcwstr(&title);
        let msg_wide = to_pcwstr(&message);

        let result = unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OKCANCEL | MB_ICONQUESTION,
            )
        };
        result == IDOK
    }

    /// Shows the folder picker dialog (`IFileOpenDialog` + `FOS_PICKFOLDERS`) and returns the file
    /// system path of the chosen folder. Cancel and failure are both `None`.
    ///
    /// Several panels of the settings dialog (bookmarks #1329 / the location to open at startup
    /// #1472) show the same thing, so it is gathered here. It uses `SIGDN_FILESYSPATH`, so if what
    /// was chosen is an **item with no real entity**, such as a library or "This PC", the
    /// retrieval fails and the result is `None` — it falls to the side where no pseudo path gets
    /// into the input field.
    pub fn browse_for_folder(parent: HWND) -> Option<String> {
        use crate::infrastructure::com_scope::ComScope;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
        use windows::Win32::UI::Shell::{
            FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
        };
        unsafe {
            let _com = ComScope::new();
            (|| -> Option<String> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let _ = dialog.SetOptions(FOS_PICKFOLDERS);
                match dialog.Show(Some(parent)) {
                    Ok(()) => {
                        let item = dialog.GetResult().ok()?;
                        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                        let mut len = 0;
                        while *pwstr.0.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(pwstr.0, len);
                        let result = String::from_utf16_lossy(slice).to_string();
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        Some(result)
                    }
                    Err(_) => None,
                }
            })()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::id;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWL_STYLE, GetDlgItem, GetNextDlgTabItem,
        GetWindowLongPtrW, WS_CLIPCHILDREN, WS_POPUP, WS_TABSTOP,
    };
    use windows::core::w;

    #[test]
    fn right_aligned_button_xs_keeps_margins_and_gaps() {
        for dpi in [96, 120, 144, 192] {
            let scale = |v: i32| v * dpi as i32 / 96;
            let widths = [136, 123, 155, BUTTON_WIDTH];
            let dialog_width = scale(600);
            let xs = DialogHelper::right_aligned_button_xs(dialog_width, &widths, dpi);

            assert_eq!(xs.len(), widths.len());
            for i in 0..widths.len() - 1 {
                assert_eq!(
                    xs[i] + scale(widths[i]) + scale(BUTTON_GAP),
                    xs[i + 1],
                    "button {i} at {dpi} DPI"
                );
            }
            assert_eq!(
                xs[3] + scale(BUTTON_WIDTH) + scale(MARGIN_RIGHT),
                dialog_width
            );
        }
    }

    #[test]
    fn right_aligned_button_xs_matches_the_equal_width_form() {
        for dpi in [96, 120, 144, 192] {
            assert_eq!(
                DialogHelper::right_aligned_button_xs(1000, &[BUTTON_WIDTH; 3], dpi),
                DialogHelper::calc_right_aligned_buttons(1000, 3, dpi)
            );
        }
    }

    /// Fits the result of the centering into the work area (#1537). On a real machine with the
    /// primary monitor at 150%, the top edge of the user-command edit dialog, centered on the
    /// settings dialog, was at y=-30 and the title bar went off screen.
    #[test]
    fn a_dialog_is_pulled_back_inside_the_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2088,
        };
        // (description, top-left of the centering, width, height, expected top-left)
        let cases = [
            ("not moved if it fits", (100, 200), 800, 600, (100, 200)),
            ("above: to the top edge", (342, -30), 922, 1190, (342, 0)),
            (
                "shifted up if it sticks out below",
                (100, 1800),
                800,
                600,
                (100, 1488),
            ),
            (
                "shifted left if it sticks out to the right",
                (3500, 100),
                800,
                600,
                (3040, 100),
            ),
            ("left: to the left edge", (-50, 100), 800, 600, (0, 100)),
            // A window larger than the work area aligns the title bar (top-left) to the visible
            // side.
            (
                "top-left aligned if larger than the area",
                (-10, -10),
                4000,
                2200,
                (0, 0),
            ),
        ];
        for (desc, origin, width, height, expected) in cases {
            assert_eq!(
                fit_into_work_area(origin, width, height, &work),
                expected,
                "{desc}"
            );
        }

        // A work area that is not at the origin (a secondary monitor, with the taskbar on top) is
        // also shifted to fit inside it.
        let secondary = RECT {
            left: 3840,
            top: 509,
            right: 5760,
            bottom: 1541,
        };
        assert_eq!(
            fit_into_work_area((3700, 400), 615, 793, &secondary),
            (3840, 509)
        );
        assert_eq!(
            fit_into_work_area((5500, 1000), 615, 793, &secondary),
            (5145, 748)
        );
    }

    /// A stand-in for a dialog for verification. As with the real thing, it is a plain window that
    /// is not of a registered class, and `IsDialogMessageW` looks at the styles of the children
    /// rather than the class, so this is enough.
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                160,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification window")
    }

    /// An input field created before the buttons. It is the origin of the cycle.
    ///
    /// **Create it with `ControlBuilder`** — if it is built with a bare `CreateWindowExW` there is
    /// no `WS_GROUP`, and the arrow-key group wraps around from the button row to here (the end of
    /// the child list is not a group boundary; #1697). Every production dialog goes through the
    /// builder, so if only the scaffolding took a different form, the form being measured would
    /// differ from the real one.
    fn edit(host: HWND) -> HWND {
        crate::presentation::dialogs::control_builder::ControlBuilder::new(host, 96)
            .class(w!("EDIT"))
            .rect(0, 0, 200, 24)
            .build()
            .expect("cannot create the verification input field")
    }

    fn style_of(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
    }

    /// The same function that `IsDialogMessageW` uses to decide the next control on Tab.
    fn next_tab_item(host: HWND, from: HWND) -> HWND {
        unsafe { GetNextDlgTabItem(host, Some(from), false) }.expect("cannot get the cycle target")
    }

    fn buttons(host: HWND) -> (HWND, HWND) {
        DialogHelper::create_ok_cancel_buttons(host, 0, 40, 120, 40, HFONT::default(), 96)
            .expect("cannot create OK/Cancel");
        unsafe {
            (
                GetDlgItem(Some(host), id::ID_OK).expect("OK not found"),
                GetDlgItem(Some(host), id::ID_CANCEL).expect("Cancel not found"),
            )
        }
    }

    #[test]
    fn the_ok_and_cancel_buttons_carry_a_tab_stop() {
        let host = host();
        let (ok, cancel) = buttons(host);

        assert_ne!(
            style_of(ok) & WS_TABSTOP.0,
            0,
            "OK has no WS_TABSTOP (it falls out of the Tab cycle)"
        );
        assert_ne!(
            style_of(cancel) & WS_TABSTOP.0,
            0,
            "Cancel has no WS_TABSTOP (it falls out of the Tab cycle)"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Measures **reachability**, not the style bit. In a window of a registered class (= every
    /// dialog of this app) `IsDialogMessageW` cycles with `GetNextDlgTabItem` + `SetFocus`, so
    /// this is the same judgment as the real route.
    #[test]
    fn the_tab_cycle_runs_from_the_input_through_ok_to_cancel() {
        let host = host();
        let edit = edit(host);
        let (ok, cancel) = buttons(host);

        assert_eq!(
            next_tab_item(host, edit),
            ok,
            "the input field is not followed by OK"
        );
        assert_eq!(
            next_tab_item(host, ok),
            cancel,
            "OK is not followed by Cancel"
        );
        assert_eq!(
            next_tab_item(host, cancel),
            edit,
            "does not wrap from Cancel to the input field"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The arrow keys move only within the button row and do not leave to the input field (#1697).
    ///
    /// What it measures is the same `GetNextDlgGroupItem` that `IsDialogMessageW` uses for the
    /// arrow keys. The style bits do not tell how far a group extends.
    #[test]
    fn the_arrow_keys_move_between_ok_and_cancel_only() {
        use windows::Win32::UI::WindowsAndMessaging::GetNextDlgGroupItem;

        let host = host();
        let edit = edit(host);
        let (ok, cancel) = buttons(host);
        let next = |from: HWND| {
            unsafe { GetNextDlgGroupItem(host, Some(from), false) }
                .expect("cannot get the in-group target")
        };

        assert_eq!(next(ok), cancel, "does not move from OK to Cancel");
        assert_eq!(next(cancel), ok, "does not wrap from Cancel to OK");
        assert_eq!(
            next(edit),
            edit,
            "the input field is in the same group as the button row"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    // -----------------------------------------------------------------------
    // Nested modals and the disabling of the parent (#1973)
    // -----------------------------------------------------------------------

    thread_local! {
        /// The `IsWindowEnabled(parent)` observed while `run_modal_loop` is running.
        ///
        /// The inside of the loop cannot be measured from outside, so the side that receives the
        /// delivered message notes it. It is separate per thread, so tests running in parallel do
        /// not mix.
        static PARENT_ENABLED_DURING_LOOP: std::cell::Cell<Option<bool>> =
            const { std::cell::Cell::new(None) };
    }

    /// A dialog for verification that destroys itself when it receives `WM_APP`.
    ///
    /// `run_modal_loop` waits in `GetMessageW`, so to run it from a test it needs a form that
    /// **always leaves on the one message posted beforehand**. Once the window is destroyed,
    /// `!IsWindow(handle)` holds and the loop leaves, so it does not block.
    unsafe extern "system" fn self_closing_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetParent, WM_APP};

        unsafe {
            if message == WM_APP {
                if let Ok(parent) = GetParent(window) {
                    PARENT_ENABLED_DURING_LOOP
                        .with(|seen| seen.set(Some(IsWindowEnabled(parent).as_bool())));
                }
                let _ = DestroyWindow(window);
                return windows::Win32::Foundation::LRESULT(0);
            }
            DefWindowProcW(window, message, wparam, lparam)
        }
    }

    /// A window equivalent to a modal, owned by the parent. It is built with the same
    /// `register_and_create_window` as the real thing.
    ///
    /// It is not shown — `EnableWindow` / `IsWindowEnabled` do not look at visibility, so showing
    /// it is not needed for measuring, and it falls to the side of not putting windows on the CI
    /// (#1922).
    fn modal_window(parent: HWND) -> HWND {
        DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerModalNestTestDialog"),
            title: "modal-nest-test",
            width: 200,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE(0),
            wnd_proc: self_closing_proc,
            state_ptr: std::ptr::null_mut(),
            dpi: 96,
        })
        .expect("cannot create the verification modal window")
    }

    fn is_enabled(window: HWND) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        unsafe { IsWindowEnabled(window).as_bool() }
    }

    /// Post it before entering the loop. The first `GetMessageW` receives it.
    fn post_self_close(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
        unsafe {
            PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0))
                .expect("failed to post for verification");
        }
    }

    /// **A dialog created under test does not appear on screen even if `WS_VISIBLE` /
    /// `WS_EX_TOPMOST` is requested** (#2682).
    ///
    /// A window with no parent is placed centered on the origin, and if visible it appears at the
    /// top-left of the user's screen during CI (the countdown of the completion action appeared
    /// topmost). This test fails if the guard is removed.
    #[test]
    fn a_dialog_created_under_test_is_neither_visible_nor_topmost() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, IsWindowVisible, WS_EX_TOPMOST,
        };

        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerHeadlessTestDialog"),
            title: "headless-test",
            width: 200,
            height: 100,
            style: WS_POPUP | WS_VISIBLE,
            ex_style: WS_EX_TOPMOST,
            wnd_proc: self_closing_proc,
            state_ptr: std::ptr::null_mut(),
            dpi: 96,
        })
        .expect("cannot create the verification window");

        // SAFETY: A window of our own, created just before. Measure it, then destroy it.
        let (visible, ex) = unsafe {
            let visible = IsWindowVisible(window).as_bool();
            let ex = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
            let _ = DestroyWindow(window);
            (visible, ex)
        };
        assert!(!visible, "the window created in the test is on screen");
        assert_eq!(
            ex & WS_EX_TOPMOST.0,
            0,
            "the window created in the test is topmost"
        );
    }

    /// Closing route 1. The symptom of #1973 is that the main window becomes live merely by
    /// closing the inner modal while the outer one is still open.
    #[test]
    fn closing_the_inner_modal_keeps_the_parent_disabled() {
        let parent = host();
        let outer = modal_window(parent);
        let inner = modal_window(parent);

        modal_parent::hold(parent, outer);
        modal_parent::hold(parent, inner);
        assert!(
            !is_enabled(parent),
            "the parent is not disabled although the modals are open"
        );

        DialogHelper::restore_parent_and_close(inner);
        assert!(
            !is_enabled(parent),
            "the parent was re-enabled merely by closing the inner one while the outer one is open"
        );

        DialogHelper::restore_parent_and_close(outer);
        assert!(
            is_enabled(parent),
            "the parent stays disabled after closing the last one"
        );

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    /// Closing route 2. The exit of `run_modal_loop` too does not restore the parent if the outer
    /// one still holds it.
    #[test]
    fn the_inner_modal_loop_leaves_the_parent_disabled() {
        let parent = host();
        let outer = modal_window(parent);
        let inner = modal_window(parent);

        modal_parent::hold(parent, outer);

        post_self_close(inner);
        DialogHelper::run_modal_loop(parent, inner);

        assert_eq!(
            PARENT_ENABLED_DURING_LOOP.with(|seen| seen.get()),
            Some(false),
            "the parent was enabled while the modal loop was running"
        );
        assert!(
            !is_enabled(parent),
            "the parent was re-enabled merely by leaving the inner loop while the outer one is open"
        );

        let _ = modal_parent::release(parent, outer);
        unsafe {
            let _ = DestroyWindow(outer);
            let _ = DestroyWindow(parent);
        }
    }

    /// The counterpart. If there is only one, the parent returns to enabled the moment the loop
    /// leaves (it does not over-disable).
    #[test]
    fn the_only_modal_re_enables_the_parent_when_its_loop_ends() {
        let parent = host();
        let dialog = modal_window(parent);

        post_self_close(dialog);
        DialogHelper::run_modal_loop(parent, dialog);

        assert_eq!(
            PARENT_ENABLED_DURING_LOOP.with(|seen| seen.get()),
            Some(false),
            "the parent was enabled while the modal loop was running"
        );
        assert!(
            is_enabled(parent),
            "the parent stays disabled after closing a lone modal"
        );

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
