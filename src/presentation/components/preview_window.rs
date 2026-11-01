//! The floating preview window (#1443).
//!
//! A **container** that shows the side-pane preview (#796 / #1507) in an independent window
//! detached from the main window. It does not create a new drawing host ([`PreviewHost`]); it
//! re-parents the one that was in the right dock to this window with `SetParent`
//! ([`PreviewHost::set_parent`]).
//!
//! ## There are not two hosts
//!
//! Quick Look (#40), which was removed in #1531, held one more host besides the right pane. The
//! content ([`PreviewContent`](super::preview_host::PreviewContent)) owns an image DIB and a guard
//! for a temporary directory and cannot be duplicated, so `PreviewController` had to carry the
//! switching of the drawing target, the refusal while suspended, and the resumption (the only
//! difference was the container). Here **the host stays one and only the container is
//! replaced**, so paging (#1408), the slideshow (#2015), the Details tab (#1507), search (#1362)
//! and image operations (#1488) work in the floating window without knowing anything. The
//! destination stays `ui_components.preview_host` and nothing else.
//!
//! ## Focus is not stolen
//!
//! It is shown with `SW_SHOWNA` and the focus stays on the list. This makes "flipping through" —
//! the content switching every time the cursor moves — work. When the user clicks this window to
//! activate it, the focus is handed to the host inside (`WM_SETFOCUS`) — if the window itself
//! held it, the key dispatch (`KeyEventFilter`) could not look up the preview lane.
//!
//! ## How it is closed
//!
//! The `×` (`WM_CLOSE`) never makes this window destroy itself; it **posts**
//! [`PreviewWindowEvent::Close`] to the owner (the main window) and lets `PreviewController`
//! close it. This is to gather the cleanup (canceling the job being generated, returning the host
//! to the main window, giving the focus back) in one place, the controller, and it also avoids
//! the reentrancy of destroying itself during the processing of `WM_CLOSE`. What is sent is
//! **"close", not a toggle**, so even if two arrive from key repeat, it does not turn into a
//! reopen (the review P2 of #40 was needed because it threw a toggle).
//!
//! ## The host is not taken down with the window
//!
//! When the owner is destroyed, Windows **destroys the windows it owns first**. If the host were
//! still a child of this window, it would be destroyed too (the state Box is freed at
//! `WM_DESTROY`), and the `PreviewHost` that the cleanup of the main window sees would point to a
//! freed state. So `WM_DESTROY` returns the host to the main window and hides it. Whichever route
//! the destruction takes, the host's lifetime ends as a child of the main window, as before.
//!
//! For the same reason, at the time of saving from the main window's `WM_DESTROY`, **this window
//! is already gone**. The position and size are noted every time they change
//! (`WM_WINDOWPOSCHANGED`), and are returned even after the window is gone
//! ([`PreviewWindow::bounds`]).
//!
//! ## Following the enabled / shown state of the main window
//!
//! A window with an owner follows the owner's **minimization**, but follows neither
//! `EnableWindow(owner, FALSE)` (modal) nor `ShowWindow(owner, SW_HIDE)` (storing in the tray).
//! The host in the right dock was a child of the main window, so both took effect automatically.
//! The main window's `WM_ENABLE` / `WM_SHOWWINDOW` call [`follow_owner_enabled`] /
//! [`hide_for_owner`] to bring them to the same state — left alone, during a modal the floating
//! window's `×` and tab strip would post to the main window and reenter the `&mut WindowState`
//! that the outside of the modal holds (the same type as #1957). While the modal is up, topmost
//! is also removed (so that a topmost floating window does not cover the confirmation dialog).

use crate::presentation::components::preview_host::PreviewHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, PreviewWindowEvent, post_app_message,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, GW_OWNER, GWLP_USERDATA,
    GetClientRect, GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect, HICON, HWND_NOTOPMOST,
    HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindow, IsWindowVisible, LoadCursorW, MINMAXINFO,
    MoveWindow, RegisterClassW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetParent, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_SETFOCUS, WM_SIZE, WM_WINDOWPOSCHANGED,
    WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};
use windows::core::{PCWSTR, w};

static PREVIEW_WINDOW_CLASS_ONCE: Once = Once::new();
/// The window class name. The key dispatch (`ui_thread`) and the in-app verification tell the
/// window apart by this name.
pub const CLASS_NAME: PCWSTR = w!("NextFilerPreviewWindow");

/// The default ratio of a side to the owner's (%). It is placed in the center.
const DEFAULT_RATIO_PERCENT: i32 = 60;
/// The lower bound of the default size (96 DPI logical pixels). So that it does not get crushed
/// even when opened from a small main window.
const MIN_DEFAULT_WIDTH: i32 = 480;
const MIN_DEFAULT_HEIGHT: i32 = 360;
/// The lower bound the user can shrink to (96 DPI logical pixels). A size at which the tab strip
/// and the details strip are not crushed.
const MIN_TRACK_WIDTH: i32 = 200;
const MIN_TRACK_HEIGHT: i32 = 150;
/// The height of the caption bar that must be on screen for a saved position to count as
/// "visible" (logical pixels). If a part that can be grabbed and moved remains on screen, the
/// user can bring it back by themselves.
const CAPTION_PROBE_HEIGHT: i32 = 24;
/// Likewise, the width of the caption bar that must lie on the work area (logical pixels). If an
/// overlap of 1px counted as "visible", it would open at a position that cannot be grabbed.
const CAPTION_PROBE_MIN_VISIBLE_WIDTH: i32 = 64;

/// The state the window owns through `GWLP_USERDATA`. Touched only from the UI thread.
struct WindowData {
    /// The destination of the close request and the DPI change notification (the main window).
    owner: HWND,
    /// The HWND of the drawing host laid inside. It is owned by `ui_components.preview_host`;
    /// here only the HWND is noted, for placement and for putting it back.
    host: HWND,
    /// Whether a close request was already sent to the owner. What is sent is an idempotent
    /// "close", but there is no reason to post it repeatedly, so it is done only once.
    close_requested: bool,
    /// The "always on top" the user chose. Removed during a modal, and restored to this when it
    /// ends.
    topmost: bool,
    /// The last window rectangle. Shared with [`PreviewWindow`] and readable after the window is
    /// destroyed.
    bounds: Rc<Cell<Option<RECT>>>,
}

/// The floating preview window. Creating it opens the window, and dropping it closes it.
///
/// The host inside is not destroyed by the drop (`WM_DESTROY` returns it to the main window and
/// hides it). After the drop, the caller puts it back to docked with [`PreviewHost::set_parent`]
/// and aligns the display flag with reality using `set_visible(false)` (one place in
/// `PreviewController`).
pub struct PreviewWindow {
    hwnd: HWND,
    /// The last window rectangle (the same one as `WindowData::bounds`).
    bounds: Rc<Cell<Option<RECT>>>,
}

impl PreviewWindow {
    /// Creates an independent window subordinate to the owner, re-parents `host` into it and shows
    /// it inactive.
    ///
    /// `bounds` is the window rectangle in screen coordinates (physical pixels). The caller
    /// decides the position with [`resolve_bounds`].
    pub fn create(
        owner: HWND,
        host: &mut PreviewHost,
        bounds: RECT,
        topmost: bool,
        dark: bool,
    ) -> windows::core::Result<Self> {
        ensure_class_registered();
        let ex_style = if topmost {
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST
        } else {
            WS_EX_TOOLWINDOW
        };
        let hwnd = unsafe {
            CreateWindowExW(
                // WS_EX_TOOLWINDOW: not shown on the taskbar (it is an auxiliary window
                // subordinate to the main window).
                ex_style,
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: do not overwrite the area of the host (and the
                // IPreviewHandler window inside it, #849) with the parent's background drawing.
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
                bounds.left,
                bounds.top,
                (bounds.right - bounds.left).max(1),
                (bounds.bottom - bounds.top).max(1),
                // Specify the owner (not a parent). It stays in front of the main window and also
                // follows its minimization.
                Some(owner),
                None,
                None,
                None,
            )?
        };
        let shared = Rc::new(Cell::new(window_rect(hwnd)));
        let data = Box::new(WindowData {
            owner,
            host: host.hwnd(),
            close_requested: false,
            topmost,
            bounds: Rc::clone(&shared),
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);
        }
        let me = Self {
            hwnd,
            bounds: shared,
        };
        // If it was opened during a modal, bring it to that state before showing it.
        if !unsafe { IsWindowEnabled(owner) }.as_bool() {
            apply_owner_enabled(hwnd, false);
        }
        me.apply_theme(dark);
        host.set_parent(hwnd, false);
        me.layout_host();
        host.set_visible(true);
        // Rebuild with the DPI of the monitor it was re-parented onto (it may appear on a monitor
        // different from the main window's).
        host.update_dpi(me.dpi());
        unsafe {
            // Leave the focus with the caller (the list).
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        Ok(me)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// The DPI of the monitor this window is on. The DPI handed out to the host is this one (not
    /// the main window's).
    pub fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96)
    }

    /// Replaces the caption string (the target file name; the caller does the formatting).
    pub fn set_title(&self, title: &str) {
        let mut wide: Vec<u16> = title.encode_utf16().collect();
        wide.push(0);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    /// Adds or removes always-on-top (`WS_EX_TOPMOST`). The focus does not move. During a modal
    /// (the owner is disabled) it only remembers the setting, and applies it when the modal ends.
    pub fn set_topmost(&self, topmost: bool) {
        let owner_enabled = match unsafe { data_of(self.hwnd) } {
            Some(data) => {
                data.topmost = topmost;
                unsafe { IsWindowEnabled(data.owner) }.as_bool()
            }
            None => true,
        };
        if owner_enabled {
            set_z_topmost(self.hwnd, topmost);
        }
    }

    /// If it is not shown (it was opened while the main window was hidden, or the main window was
    /// restored from the tray), shows it inactive.
    pub fn show(&self) {
        unsafe {
            if !IsWindowVisible(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }
    }

    /// Aligns the light/dark of the title bar with the theme (from
    /// `LayoutController::apply_theme_all`). The host receives its own colors through its own
    /// `apply_theme`.
    pub fn apply_theme(&self, dark: bool) {
        use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
        let value: u32 = u32::from(dark);
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    /// The last window rectangle (screen coordinates, physical pixels). For saving.
    ///
    /// **It is returned even if the window is already destroyed.** At the time of the main
    /// window's `WM_DESTROY` (= the save point of a normal exit), the owner's destruction has
    /// already destroyed the windows it owns, so `GetWindowRect` fails. It returns the value noted
    /// every time the window moved (`WM_WINDOWPOSCHANGED`).
    pub fn bounds(&self) -> Option<RECT> {
        if unsafe { IsWindow(Some(self.hwnd)) }.as_bool()
            && let Some(rect) = window_rect(self.hwnd)
        {
            self.bounds.set(Some(rect));
        }
        self.bounds.get()
    }

    /// Lays the host again over the whole client area.
    fn layout_host(&self) {
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_ok()
                && let Some(data) = data_of(self.hwnd)
            {
                let _ = MoveWindow(
                    data.host,
                    0,
                    0,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    true,
                );
            }
        }
    }
}

/// The window rectangle of `hwnd`. The rectangle is kept even while the main window is minimized
/// (this window is just hidden).
fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }
        .is_ok()
        .then_some(rect)
}

/// Adds or removes topmost (the z-order only; position, size and activation are not touched).
fn set_z_topmost(hwnd: HWND, topmost: bool) {
    let after = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Aligns one floating window with the owner's enabled / disabled state. While disabled, topmost
/// is also removed.
fn apply_owner_enabled(hwnd: HWND, enabled: bool) {
    unsafe {
        let _ = EnableWindow(hwnd, enabled);
    }
    if let Some(data) = unsafe { data_of(hwnd) }
        && data.topmost
    {
        set_z_topmost(hwnd, enabled);
    }
}

/// Visits every window of this class owned by `owner`. It does not go through `WindowState`
/// because the caller (the main window's `WM_ENABLE`) is in the middle of opening or closing a
/// modal, and the borrow of the state is held on the outside.
fn for_each_owned(owner: HWND, mut f: impl FnMut(HWND)) {
    let mut after: Option<HWND> = None;
    while let Ok(hwnd) = unsafe { FindWindowExW(None, after, CLASS_NAME, PCWSTR::null()) } {
        if hwnd.is_invalid() {
            break;
        }
        if unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| o == owner) {
            f(hwnd);
        }
        after = Some(hwnd);
    }
}

/// Called from the main window's `WM_ENABLE`. During a modal, the floating window also stops
/// accepting input (the module comment at the top, "Following the enabled / shown state of the
/// main window").
pub fn follow_owner_enabled(owner: HWND, enabled: bool) {
    for_each_owned(owner, |hwnd| apply_owner_enabled(hwnd, enabled));
}

/// Called when the main window is hidden with `ShowWindow(SW_HIDE)` (storing in the tray). The
/// re-show is done by `PreviewController` when the main window appears
/// ([`PreviewWindow::show`]).
pub fn hide_for_owner(owner: HWND) {
    for_each_owned(owner, |hwnd| unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    });
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY returns the host to the main window and frees the
        // WindowData Box. If it is already destroyed together with the owner, do nothing.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Decides the position to open at (a pure function). If the saved rectangle is at a visible
/// place it is returned; otherwise a rectangle centered on the owner, at the ratio
/// [`DEFAULT_RATIO_PERCENT`] of the owner, is returned.
///
/// `visible` is the judgment of "whether the caption bar of this rectangle lies on some monitor",
/// and in production it is [`caption_on_screen`]. When the monitor configuration changed (it had
/// been placed on a monitor that was removed), this keeps it from opening at an invisible place
/// and ending up "opened but not visible".
pub fn resolve_bounds(
    saved: Option<RECT>,
    owner: Option<RECT>,
    dpi: u32,
    visible: impl Fn(&RECT) -> bool,
) -> RECT {
    let dpi = dpi.max(96) as i32;
    let scale = |v: i32| v * dpi / 96;
    // Check the lower bound of the saved rectangle's size with the **unscaled value**. The DPI of
    // the monitor the saved rectangle is on is unknown here, and scaling by the main window's
    // DPI would throw away a window that was shrunk small on a low-DPI monitor. What we want to
    // reject here is only a collapsed (broken by hand) rectangle.
    if let Some(r) = saved
        && r.right - r.left >= MIN_TRACK_WIDTH
        && r.bottom - r.top >= MIN_TRACK_HEIGHT
        && visible(&r)
    {
        return r;
    }
    let Some(o) = owner else {
        let origin = scale(64);
        return RECT {
            left: origin,
            top: origin,
            right: origin + scale(MIN_DEFAULT_WIDTH),
            bottom: origin + scale(MIN_DEFAULT_HEIGHT),
        };
    };
    let ow = o.right - o.left;
    let oh = o.bottom - o.top;
    // The lower bound is based on logical pixels, but it is not made larger than the owner.
    let min_w = scale(MIN_DEFAULT_WIDTH).min(ow);
    let min_h = scale(MIN_DEFAULT_HEIGHT).min(oh);
    let width = (ow * DEFAULT_RATIO_PERCENT / 100).max(min_w);
    let height = (oh * DEFAULT_RATIO_PERCENT / 100).max(min_h);
    let left = o.left + (ow - width) / 2;
    let top = o.top + (oh - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Whether the caption bar of `rect` (from the top edge, [`CAPTION_PROBE_HEIGHT`]) lies on the
/// work area of some monitor with a grabbable width ([`CAPTION_PROBE_MIN_VISIBLE_WIDTH`]) or
/// more.
pub fn caption_on_screen(rect: &RECT, dpi: u32) -> bool {
    let dpi = dpi.max(96) as i32;
    let probe = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.top + CAPTION_PROBE_HEIGHT * dpi / 96,
    };
    let monitor = unsafe { MonitorFromRect(&probe, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return false;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return false;
    }
    caption_overlaps_enough(
        &probe,
        &info.rcWork,
        CAPTION_PROBE_MIN_VISIBLE_WIDTH * dpi / 96,
    )
}

/// Whether the overlap of the caption bar `probe` and the work area `work` is at least
/// `min_width` wide (the full width of the bar if the bar is narrower than that) and at least
/// half the height of the bar.
fn caption_overlaps_enough(probe: &RECT, work: &RECT, min_width: i32) -> bool {
    let w = probe.right.min(work.right) - probe.left.max(work.left);
    let h = probe.bottom.min(work.bottom) - probe.top.max(work.top);
    w >= min_width.min(probe.right - probe.left) && h * 2 >= probe.bottom - probe.top
}

/// If the destination of key input (`GetAncestor(hwnd, GA_ROOT)`) is this window, maps it to the
/// main window (the owner), which is the one that looks up the key filter. Anything else is
/// returned as is.
///
/// The floating window is not in the main window's ledger (`window_registry`), so without the
/// mapping a key inside the floating window reaches none of `F3`, paging and `/`
/// (`ui_thread::run_message_loop`).
pub fn key_root(root: HWND) -> HWND {
    if crate::presentation::accessibility::bar::is_class(root, CLASS_NAME)
        && let Ok(owner) = unsafe { GetWindow(root, GW_OWNER) }
        && !owner.is_invalid()
    {
        return owner;
    }
    root
}

/// Takes out the state in `GWLP_USERDATA`. `None` when it is not set (right after creation until
/// `SetWindowLongPtrW`).
///
/// # Safety
///
/// Call only on the UI thread.
unsafe fn data_of<'a>(hwnd: HWND) -> Option<&'a mut WindowData> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowData;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

fn ensure_class_registered() {
    PREVIEW_WINDOW_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: HICON::default(),
            ..Default::default()
        };
        RegisterClassW(&class);
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Lay the host again over the whole client area.
        WM_SIZE => {
            if let Some(data) = unsafe { data_of(hwnd) } {
                let width = (lparam.0 & 0xFFFF) as i32;
                let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                unsafe {
                    let _ = MoveWindow(data.host, 0, 0, width, height, true);
                }
            }
            LRESULT(0)
        }
        // Note the position and size (to save after the window is destroyed; see the module
        // comment). The coordinates while minimized (-32000) are not noted. It also produces
        // `WM_SIZE` / `WM_MOVE`, so it is passed on to the default processing too.
        WM_WINDOWPOSCHANGED => {
            if let Some(data) = unsafe { data_of(hwnd) }
                && !unsafe { IsIconic(hwnd) }.as_bool()
                && let Some(rect) = window_rect(hwnd)
            {
                data.bounds.set(Some(rect));
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // The lower bound the user can shrink to (a size at which the tab strip and the details
        // strip are not crushed).
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
                unsafe {
                    (*info).ptMinTrackSize.x = MIN_TRACK_WIDTH * dpi / 96;
                    (*info).ptMinTrackSize.y = MIN_TRACK_HEIGHT * dpi / 96;
                }
            }
            LRESULT(0)
        }
        // When activated, hand the focus to the host inside. If the window itself held it, the key
        // dispatch could not look up the preview lane (`PreviewFocus::Body`).
        WM_SETFOCUS => {
            if let Some(data) = unsafe { data_of(hwnd) } {
                unsafe {
                    let _ = SetFocus(Some(data.host));
                }
            }
            LRESULT(0)
        }
        // Do not destroy itself; throw "close" to the owner and let the controller close it.
        WM_CLOSE => {
            if let Some(data) = unsafe { data_of(hwnd) }
                && !data.close_requested
            {
                data.close_requested = true;
                post_app_message(
                    data.owner,
                    AppMessage::PreviewWindow(PreviewWindowEvent::Close),
                );
            }
            LRESULT(0)
        }
        // Moving between monitors or a display scale change (handled the same as #1126). Move to
        // the suggested rectangle, and the owner side (`PreviewController`) rebuilds the host's
        // font and margins with the new DPI. The owner of the host is the latter, so this side
        // only notifies it.
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let r = unsafe { *suggested };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            if let Some(data) = unsafe { data_of(hwnd) } {
                post_app_message(
                    data.owner,
                    AppMessage::PreviewWindow(PreviewWindowEvent::DpiChanged),
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowData;
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let data = Box::from_raw(ptr);
                    // Do not take the host down with the window (the module comment at the top,
                    // "The host is not taken down with the window"). If it is still a child of
                    // this window, return it to the main window and hide it. If the controller
                    // already returned it first, do nothing.
                    if GetParent(data.host).is_ok_and(|p| p == hwnd) {
                        let _ = ShowWindow(data.host, SW_HIDE);
                        let _ = SetParent(data.host, Some(data.owner));
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn a_visible_saved_rect_is_kept() {
        let saved = rect(1500, 200, 600, 500);
        let got = resolve_bounds(Some(saved), Some(rect(0, 0, 1200, 900)), 96, |_| true);
        assert_eq!(got, saved);
    }

    #[test]
    fn an_off_screen_saved_rect_falls_back_to_the_owner_centre() {
        let owner = rect(100, 100, 1000, 800);
        let got = resolve_bounds(Some(rect(-5000, -5000, 600, 500)), Some(owner), 96, |_| {
            false
        });
        // 60% is 600x480. Placed at the center of the owner.
        assert_eq!(got, rect(300, 260, 600, 480));
    }

    #[test]
    fn a_collapsed_saved_rect_falls_back_to_the_owner_centre() {
        let owner = rect(0, 0, 1000, 1000);
        let got = resolve_bounds(Some(rect(10, 10, 20, 20)), Some(owner), 96, |_| true);
        assert_eq!(got, rect(200, 200, 600, 600));
    }

    #[test]
    fn the_default_size_does_not_drop_below_the_scaled_minimum() {
        // Even for a small owner it is widened up to the lower bound (1.5 times 480x360), but it
        // does not exceed the owner.
        let owner = rect(0, 0, 800, 500);
        let got = resolve_bounds(None, Some(owner), 144, |_| true);
        assert_eq!(got.right - got.left, 720);
        assert_eq!(got.bottom - got.top, 500);
    }

    /// Checked with real windows: a notification from the host inside the floating window reaches
    /// the owner (the main window), and the key destination is also mapped to the owner. After
    /// closing, the host is back as a child of the main window.
    #[test]
    fn a_floating_host_reports_to_the_owner_and_returns_to_it_when_closed() {
        use crate::presentation::components::preview_host::PreviewColors;
        use windows::Win32::UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owner window");
        let colors = PreviewColors::from_tokens(
            crate::presentation::theme::Theme::new(&None).colors(),
            false,
        );
        let mut host = PreviewHost::create(owner, colors).expect("host");
        let window = PreviewWindow::create(
            owner,
            &mut host,
            rect(-32000, -32000, 400, 300),
            false,
            false,
        )
        .expect("preview window");

        assert_eq!(unsafe { GetParent(host.hwnd()) }.ok(), Some(window.hwnd()));
        assert_eq!(
            crate::presentation::components::preview_host::notify_target(host.hwnd()),
            Some(owner)
        );
        assert_eq!(key_root(window.hwnd()), owner);
        assert_eq!(key_root(owner), owner);

        drop(window);
        assert_eq!(unsafe { GetParent(host.hwnd()) }.ok(), Some(owner));
        drop(host);
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }

    /// A graze of 1px does not count as "visible" (it would open at a position that cannot be
    /// grabbed).
    #[test]
    fn a_caption_that_barely_touches_the_work_area_is_not_on_screen() {
        let work = rect(0, 0, 1920, 1040);
        let probe = |left: i32, top: i32| rect(left, top, 600, 24);
        assert!(!caption_overlaps_enough(&probe(1919, 100), &work, 64));
        assert!(!caption_overlaps_enough(&probe(100, 1035), &work, 64));
        assert!(caption_overlaps_enough(&probe(1800, 100), &work, 64));
        assert!(caption_overlaps_enough(&probe(-500, 0), &work, 64));
    }

    /// Creates a real owner window, a floating window and a host. The caller does the cleanup.
    fn owner_and_window() -> (HWND, PreviewHost, PreviewWindow) {
        use crate::presentation::components::preview_host::PreviewColors;
        use windows::Win32::UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owner window");
        let colors = PreviewColors::from_tokens(
            crate::presentation::theme::Theme::new(&None).colors(),
            false,
        );
        let mut host = PreviewHost::create(owner, colors).expect("host");
        let window = PreviewWindow::create(
            owner,
            &mut host,
            rect(-32000, -32000, 400, 300),
            false,
            false,
        )
        .expect("preview window");
        (owner, host, window)
    }

    /// Destroying the main window destroys the windows it owns first. Even after that (= at the
    /// save point of the main window's `WM_DESTROY`), the last position is returned. Failure =
    /// the floating window's position is not saved on a normal exit.
    #[test]
    fn the_last_bounds_survive_the_owner_being_destroyed() {
        let (owner, host, window) = owner_and_window();
        unsafe {
            let _ = MoveWindow(window.hwnd(), -31000, -31000, 520, 410, false);
        }
        unsafe {
            let _ = DestroyWindow(owner);
        }
        assert!(!unsafe { IsWindow(Some(window.hwnd())) }.as_bool());
        assert_eq!(window.bounds(), Some(rect(-31000, -31000, 520, 410)));
        drop(window);
        drop(host);
    }

    /// The floating window follows the main window being disabled (modal) and hidden (stored in
    /// the tray).
    #[test]
    fn the_window_follows_the_owner_being_disabled_and_hidden() {
        let (owner, host, window) = owner_and_window();
        follow_owner_enabled(owner, false);
        assert!(!unsafe { IsWindowEnabled(window.hwnd()) }.as_bool());
        follow_owner_enabled(owner, true);
        assert!(unsafe { IsWindowEnabled(window.hwnd()) }.as_bool());

        assert!(unsafe { IsWindowVisible(window.hwnd()) }.as_bool());
        hide_for_owner(owner);
        assert!(!unsafe { IsWindowVisible(window.hwnd()) }.as_bool());
        window.show();
        assert!(unsafe { IsWindowVisible(window.hwnd()) }.as_bool());

        drop(window);
        drop(host);
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
