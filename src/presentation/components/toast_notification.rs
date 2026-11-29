/// The toast notification component
///
/// Shows a temporary popup notification at the lower left of the main window (above the status
/// bar). A general-purpose design that can be used just by calling `ToastManager::show()`.
///
/// # Usage
/// ```ignore
/// state.ui.toast_manager.show(ToastOptions::success("Folder registered"));
/// state.ui.toast_manager.show(ToastOptions::error("Copy failed").with_duration(5000));
/// ```
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, CreateCompatibleDC, CreateSolidBrush, DRAW_TEXT_FORMAT,
    DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetClientRect, GetWindowLongPtrW, GetWindowRect, IDC_ARROW, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, LoadCursorW, RegisterClassW, SW_SHOWNA, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_CAPTURECHANGED, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_NCCREATE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::notification_history::NotificationHistory;
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::theme::ColorTokens;

/// The window class name of the toast.
const CLASS_NAME: PCWSTR = w!("NextFilerToast");

// ---- Layout constants (logical pixel values at 96 DPI) ----
const TOAST_WIDTH: i32 = 320;
/// The minimum height of a toast. Text of up to 2 lines fits in this height, and it grows from the
/// 3rd line (#2772).
const TOAST_HEIGHT: i32 = 56;
/// The vertical margin of the wrapped text. 2 lines (32px at Caption 12px) + 12px above and below
/// matches the minimum height of 56px.
const TOAST_TEXT_VERTICAL_PADDING: i32 = 12;
/// The maximum number of lines a toast grows to (#2772). Beyond it, the end of the last line
/// becomes `…` — the full text can be read in the notification history (#1411). Toasts stack up
/// from the lower left of the window, so growing without limit would cover the windows above.
const TOAST_MAX_TEXT_LINES: i32 = 8;
/// The format for measuring and drawing the message (#2772).
///
/// - `DT_WORDBREAK`: wraps at the width. Japanese breaks per character even without spaces
///   (measurement).
/// - `DT_EDITCONTROL`: breaks a long word without spaces (a path, a URL) within the width. With
///   `DT_WORDBREAK` alone the word does not break and protrudes to the right of the rectangle and
///   is cut (measurement: 574px against a width of 276px). This flag is also what keeps the last
///   line from showing as cut vertically in the middle when stopped at the line limit.
/// - `DT_NOPREFIX`: does not swallow a `&` in a name as an underline directive.
///
/// `DT_END_ELLIPSIS` is added on the drawing side only — if added on the measuring side,
/// `DT_CALCRECT` may return the rectangle of the abbreviated form instead of wrapping.
const TOAST_TEXT_FORMAT: DRAW_TEXT_FORMAT =
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_WORDBREAK.0 | DT_EDITCONTROL.0 | DT_NOPREFIX.0);
/// The margin from the left edge of the window
const TOAST_MARGIN: i32 = 16;
/// The spacing when toasts overlap
const TOAST_SPACING: i32 = 8;
/// The width of the accent bar at the left edge
const TOAST_ACCENT_WIDTH: i32 = 6;
/// The left margin of the text (right of the accent bar + inner padding)
const TOAST_TEXT_LEFT_PADDING: i32 = TOAST_ACCENT_WIDTH + 10;
/// The right margin of the text
const TOAST_TEXT_RIGHT_PADDING: i32 = 10;
/// The side of the glyph that shows the kind in high contrast (#1108)
const TOAST_GLYPH_SIZE: i32 = 16;
/// The left margin of the glyph in high contrast
const TOAST_GLYPH_LEFT_PADDING: i32 = 10;
/// The gap between the glyph and the text in high contrast
const TOAST_GLYPH_TEXT_GAP: i32 = 8;
/// The default display time (ms)
const TOAST_DEFAULT_DURATION_MS: u32 = 3000;
/// The timer ID (each toast window has its own HWND, so they do not collide)
const TOAST_TIMER_ID: usize = 1;

static TOAST_CLASS_ONCE: Once = Once::new();

// ============================================================
// Public API
// ============================================================

/// The kind of toast. It is reflected in the color of the accent bar at the left edge in
/// light/dark, and in the shape of the glyph at the left edge in high contrast (#1108).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    /// Information (`SystemFillColorAttention` = blue)
    Info,
    /// Success (`SystemFillColorSuccess` = green)
    Success,
    /// Warning (`SystemFillColorCaution` = amber)
    Warning,
    /// Error (`SystemFillColorCritical` = red)
    Error,
}

/// The colors of the toast (`COLORREF` = 0x00BBGGRR).
///
/// A thin derived view of [`ColorTokens`]. `LayoutController::apply_theme_all` hands it to
/// [`ToastManager::apply_theme`] (#1108).
#[derive(Clone, Copy)]
pub struct ToastColors {
    /// The body background.
    pub bg: COLORREF,
    /// The text of the message, and the kind glyph in high contrast.
    pub text: COLORREF,
    /// The 1px border on the outer edge.
    pub border: COLORREF,
    /// The accent of [`ToastKind::Info`].
    pub info: COLORREF,
    /// The accent of [`ToastKind::Success`].
    pub success: COLORREF,
    /// The accent of [`ToastKind::Warning`].
    pub warning: COLORREF,
    /// The accent of [`ToastKind::Error`].
    pub error: COLORREF,
    /// Whether this is the high-contrast color scheme. When true, the four accents have the same
    /// value, so the kind is shown by the shape of [`ToastKind::glyph`] rather than by color.
    pub high_contrast: bool,
}

impl ToastColors {
    /// Derives the toast colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            // It is a popup floating above the list, so the surface uses the background of the
            // bottom layer of the window rather than the content layer (handled the same as the
            // info chip, #896).
            bg: tokens.solid_background_base,
            text: tokens.text_primary,
            border: tokens.control_stroke_default,
            info: tokens.system_fill_attention,
            success: tokens.system_fill_success,
            warning: tokens.system_fill_caution,
            error: tokens.system_fill_critical,
            high_contrast: tokens.high_contrast,
        }
    }
}

/// The toast display options
pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    /// The display time (ms). If `None`, the default value (3000ms) is used.
    pub duration_ms: Option<u32>,
    /// The URI opened with the default handler when clicked (#803). If `None`, a click only
    /// dismisses it.
    pub click_uri: Option<String>,
}

impl ToastOptions {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Info,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Success,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Warning,
            duration_ms: None,
            click_uri: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Error,
            duration_ms: None,
            click_uri: None,
        }
    }

    /// Overrides the display time
    pub fn with_duration(mut self, ms: u32) -> Self {
        self.duration_ms = Some(ms);
        self
    }

    /// Sets the URI to open on click (the update notification of #803 guides the user to the
    /// release page). The toast is also dismissed after opening (keeping the existing behavior of
    /// click = acknowledged).
    pub fn with_click_uri(mut self, uri: impl Into<String>) -> Self {
        self.click_uri = Some(uri.into());
        self
    }
}

/// Manages toast notifications. Used by storing it in `UIState`.
pub struct ToastManager {
    parent: HWND,
    /// The extra offset reserved from the bottom edge of the window (the height of the status bar
    /// and so on, in logical pixels at 96 DPI)
    bottom_offset: i32,
    /// The current DPI (default 96)
    dpi: u32,
    /// The colors derived from the current theme (#1108)
    colors: ToastColors,
    /// The list of toast HWNDs currently shown (stacked from bottom to top)
    active_toasts: Vec<HWND>,
    /// Notifications that arrived while the main window was not on screen. Both hidden (stored in
    /// the tray, hidden start with `--tray`, #2200) and minimized (#2206). When the main window
    /// returns to the screen, [`flush_pending`](Self::flush_pending) shows them in the order they
    /// arrived.
    pending: Vec<ToastOptions>,
    /// The history of notifications shown (#1411). A note for looking back at toasts that were
    /// dismissed automatically.
    history: NotificationHistory,
}

impl ToastManager {
    /// `bottom_offset`: the height excluded from the bottom edge of the window (logical pixels at
    /// 96 DPI)
    pub fn new(parent: HWND, bottom_offset: i32, colors: ToastColors) -> Self {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi > 0 { dpi } else { 96 };
        Self {
            parent,
            bottom_offset,
            dpi,
            colors,
            active_toasts: Vec::new(),
            pending: Vec::new(),
            history: NotificationHistory::new(),
        }
    }

    /// Replaces the height excluded from the bottom edge of the window (logical px at 96 DPI).
    ///
    /// The margin changes when the status bar is shown or hidden (#1505). Toasts already shown are
    /// not moved (moving something that disappears in a few seconds is more noticeable) — the
    /// next ones shown take the new position.
    pub fn set_bottom_offset(&mut self, bottom_offset: i32) {
        self.bottom_offset = bottom_offset;
    }

    /// Called on a DPI change (from the `WM_DPICHANGED` handler)
    pub fn update_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    /// Replaces the colors on a theme change (from `LayoutController::apply_theme_all`, #1108).
    ///
    /// A toast already shown ends its life (3 seconds by default) keeping the colors it was
    /// created with. The same policy as dialogs (#903): "an open window freezes the mode at its
    /// creation, and the next window opened gets the new mode".
    pub fn apply_theme(&mut self, colors: ToastColors) {
        self.colors = colors;
    }

    /// Converts logical pixels to physical pixels
    fn scale(&self, px: i32) -> i32 {
        px * self.dpi as i32 / 96
    }

    /// The history of notifications shown (#1411). The list dialog reads it.
    pub fn history(&self) -> &NotificationHistory {
        &self.history
    }

    /// Shows a toast. When several are shown at once, they stack from bottom to top.
    ///
    /// If the main window is not on screen — hidden (stored in the tray, hidden start with
    /// `--tray`, #2200) or minimized (#2206) — **the display is deferred**, and
    /// [`flush_pending`](Self::flush_pending) shows it when the main window returns to the
    /// screen. An owned popup appears on screen whether the owner is hidden or minimized
    /// (measurement: `IsWindowVisible=1`; when hidden it is visible in the screen DC, and when
    /// minimized `GetWindowRect` builds it off screen relative to `(-32000,-32000)`), so unless
    /// we check here, the toast alone floats at a place where, from the user's side, there is
    /// nothing.
    pub fn show(&mut self, options: ToastOptions) {
        // Note it in the history (#1411). It is recorded **before the window creation can
        // succeed or fail** because this is the single merge point of the verb "show a
        // notification" — a notification whose `CreateWindowExW` failed is exactly one the user
        // never saw, so keeping only the successful ones would be backwards. Deferred
        // notifications are stacked here for the same reason (the history dialog can be opened
        // even while stored in the tray).
        self.history.push(options.kind, options.message.clone());

        if !self.parent_is_on_screen() {
            self.pending.push(options);
            return;
        }
        self.present(options);
    }

    /// Shows, in the order they arrived, the notifications deferred while the main window was not
    /// on screen (#2200 / #2206). Called via `AppMessage::ToastsFlushRequested` from the main
    /// window's `WM_SHOWWINDOW` (return from hidden) and `WM_SIZE(SIZE_RESTORED|SIZE_MAXIMIZED)`
    /// (return from minimized). If the window has vanished from the screen again between the post
    /// and the processing, it keeps holding them without showing (it is called again at the next
    /// signal). A window stored in the tray with `WM_CLOSE` while minimized (hidden and
    /// minimized) is still minimized at the `WM_SHOWWINDOW` of `SW_SHOW`, so it keeps holding
    /// them, and they flow at the `WM_SIZE` of the following `SW_RESTORE`.
    pub fn flush_pending(&mut self) {
        if self.pending.is_empty() || !self.parent_is_on_screen() {
            return;
        }
        for options in std::mem::take(&mut self.pending) {
            self.present(options);
        }
    }

    /// Whether there are deferred notifications. The main window's `WM_SIZE` arrives on every
    /// frame even during a drag resize, so the restore arm checks this before posting
    /// `ToastsFlushRequested` (#2206).
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Whether a toast shown now would appear at once, rather than be held until the main window
    /// returns to the screen. A notice that is only true at the moment it is raised (a device
    /// request still waiting, #3330) is raised only when this holds.
    pub fn can_present_now(&self) -> bool {
        self.parent_is_on_screen()
    }

    /// Whether the main window is on screen. `IsWindowVisible` is the presence of `WS_VISIBLE`, so
    /// a window built without `WS_VISIBLE` by a `--tray` start and the `SW_HIDE` of `hide_to_tray`
    /// are both false alike. Minimization (#2206) only moves it to `(-32000,-32000)` while keeping
    /// `WS_VISIBLE`, so it is checked separately with `IsIconic` — if storing in the tray is
    /// disabled, `SC_MINIMIZE` falls through to `DefWindowProc` and minimizes normally.
    fn parent_is_on_screen(&self) -> bool {
        unsafe { IsWindowVisible(self.parent).as_bool() && !IsIconic(self.parent).as_bool() }
    }

    /// Builds the toast window and shows it. Called from only two places: [`show`](Self::show)
    /// (the main window is displayed) and [`flush_pending`](Self::flush_pending) (the deferred
    /// ones). The history was already stacked by `show`, so it is not stacked here.
    fn present(&mut self, options: ToastOptions) {
        // Remove windows that have already been closed
        self.active_toasts
            .retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });

        // The height is decided from the result of measuring the wrapped text (#2772). The width
        // and font used for measuring are the same as what `paint_toast` draws (`text_width_px` /
        // Caption / `TOAST_TEXT_FORMAT`).
        let measured = measure_message(&options.message, self.dpi, self.colors.high_contrast);
        let text_height = capped_text_height(measured);
        let height = toast_height(self.dpi, text_height);
        let (x, y) = self.next_position(height);
        let duration_ms = options.duration_ms.unwrap_or(TOAST_DEFAULT_DURATION_MS);

        // UTF-16 encoding (with a null terminator)
        let message_wide: Vec<u16> = options
            .message
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let state = Box::new(ToastState {
            message: message_wide,
            kind: options.kind,
            dpi: self.dpi,
            colors: self.colors,
            text_height,
            click_uri: options.click_uri,
            pressed: false,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!(""),
                WS_POPUP,
                x,
                y,
                self.scale(TOAST_WIDTH),
                height,
                Some(self.parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )
        };

        if let Ok(hwnd) = hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                let _ = SetTimer(Some(hwnd), TOAST_TIMER_ID, duration_ms, None);
            }
            self.active_toasts.push(hwnd);
        }
    }

    /// Calculates the screen coordinates at which to show the next toast of height `toast_h`
    /// (physical px), stacking from the lower left.
    ///
    /// The toasts being shown have varying heights (#2772), so the actual height of each window is
    /// stacked rather than count × a fixed height. A window built before a DPI change is also
    /// counted by that window's actual size.
    fn next_position(&self, toast_h: i32) -> (i32, i32) {
        unsafe {
            // GetWindowRect returns screen coordinates in physical pixels
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);

            // Convert all constants to physical pixels before calculating
            let margin = self.scale(TOAST_MARGIN);
            let spacing = self.scale(TOAST_SPACING);
            let bottom_off = self.scale(self.bottom_offset);

            let stack_offset: i32 = self
                .active_toasts
                .iter()
                .map(|&hwnd| {
                    let mut toast = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut toast);
                    toast.bottom - toast.top + spacing
                })
                .sum();
            let x = rect.left + margin;
            let y = rect.bottom - bottom_off - toast_h - margin - stack_offset;
            (x, y)
        }
    }
}

impl Drop for ToastManager {
    fn drop(&mut self) {
        // Destroy the remaining toasts (cleanup when the main window exits)
        for &hwnd in &self.active_toasts {
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

// ============================================================
// Internal implementation
// ============================================================

/// The state held by the toast window (stored in GWLP_USERDATA)
struct ToastState {
    /// A null-terminated UTF-16 string
    message: Vec<u16>,
    kind: ToastKind,
    /// The DPI used when drawing
    dpi: u32,
    /// The colors frozen at creation (#1108)
    colors: ToastColors,
    /// The height of the wrapped text (physical px, capped at the line limit, #2772). The value
    /// `present` measured; drawing places a band of this height at the vertical center of the
    /// window (`DT_VCENTER` has no effect on multiple lines).
    text_height: i32,
    /// The URI opened on click (#803). If `None`, a click only dismisses it.
    click_uri: Option<String>,
    /// Whether the left button went down on this toast (#3330). Only a button-up that follows such
    /// a press is a click: a toast appears without capturing the mouse, so the release of a press
    /// made elsewhere can land on it. Expanding a tree node with ▶ starts the listing on the
    /// button-down, a jammed device fails within milliseconds, and its toast appears under the
    /// cursor before the button is released (toasts open at the lower left, over the tree). That
    /// release closed the toast at once, before it could be read (seen on a real device, then
    /// reproduced with a forced failure and a real mouse).
    pressed: bool,
}

impl ToastKind {
    /// The color of the accent bar at the left edge. In high contrast the four kinds have the same
    /// value, so there the bar is not drawn and the kind is shown by the shape of
    /// [`glyph`](Self::glyph).
    fn accent_color(self, colors: &ToastColors) -> COLORREF {
        match self {
            ToastKind::Info => colors.info,
            ToastKind::Success => colors.success,
            ToastKind::Warning => colors.warning,
            ToastKind::Error => colors.error,
        }
    }

    /// The Fluent glyph that shows the kind in high contrast (#1108).
    ///
    /// The high-contrast scheme is built from two values, "visible / not visible", and cannot be
    /// painted in four colors, so the kinds are told apart by **shape** rather than color.
    fn glyph(self) -> u16 {
        match self {
            ToastKind::Info => glyph::INFO,
            ToastKind::Success => glyph::SUCCESS,
            ToastKind::Warning => glyph::WARNING,
            ToastKind::Error => glyph::ERROR,
        }
    }
}

/// The margin at the left edge of the text. In high contrast the accent bar is not drawn and the
/// kind glyph is placed at its position, so the text shifts right by the glyph (#1108).
const fn text_left_padding(high_contrast: bool) -> i32 {
    if high_contrast {
        TOAST_GLYPH_LEFT_PADDING + TOAST_GLYPH_SIZE + TOAST_GLYPH_TEXT_GAP
    } else {
        TOAST_TEXT_LEFT_PADDING
    }
}

fn ensure_class_registered() {
    TOAST_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // If the background and border are taken from the theme tokens (#1108), then in light
            // the background #F3F3F3 and border #E5E5E5 are only a few shades away from the list
            // surface #F9F9F9. The floating feel comes from the OS drop shadow rather than from
            // the colors (independent of the theme and of high contrast). Handled the same as the
            // info chip (#896), a self-drawn popup of the same type.
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // The class cursor (#1746). A window whose `hCursor` is NULL is the same as declaring
            // "the cursor stays in its previous shape", and `DefWindowProc` does not call
            // `SetCursor` at `WM_SETCURSOR`. The toast appears at the lower left of the window
            // (`next_position`), so depending on the window width its x range overlaps the tree
            // splitter band that shows `IDC_SIZEWE`, and coming down from the splitter band as is
            // carries the left-right resize cursor into the toast. It is a real mouse target that
            // opens the click URI on `WM_LBUTTONUP`, so it cannot be made transparent with
            // `HTTRANSPARENT` like the info chip (#896).
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                // Save lpCreateParams (the raw pointer of Box<ToastState>) in GWLP_USERDATA
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ToastState;
                if !state_ptr.is_null() {
                    paint_toast(hwnd, &*state_ptr);
                } else {
                    // Even if state is not set, clear the update region with BeginPaint/EndPaint
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TOAST_TIMER_ID {
                    let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // The press is captured, so its release comes back here even outside the toast
                // and the mark is always cleared (#3330).
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
                if !state_ptr.is_null() {
                    (*state_ptr).pressed = true;
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
                if !state_ptr.is_null() {
                    (*state_ptr).pressed = false;
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // Only the release, over the toast, of a press made on this toast is a click
                // (`ToastState::pressed`, #3330): the release of a press made elsewhere (▶ in the
                // tree) is ignored, and so is a press dragged off the toast.
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
                if state_ptr.is_null() || !(*state_ptr).pressed {
                    return LRESULT(0);
                }
                (*state_ptr).pressed = false;
                let _ = ReleaseCapture();
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                if x < client.left || x >= client.right || y < client.top || y >= client.bottom {
                    return LRESULT(0);
                }
                // If there is a click URI, open it and then close (#803). Closing before opening
                // would invalidate the parent window of ShellExecuteW, so the order is "open →
                // close".
                //
                // The URI is opened **after taking it out** of `ToastState`. `ShellExecuteW` may
                // process messages internally, so a WM_TIMER or a second click can reenter in the
                // meantime, and `DestroyWindow` → `WM_DESTROY` may free `ToastState`. Passing it
                // on while still borrowed would leave it pointing at freed memory.
                let click_uri = (*state_ptr).click_uri.clone();
                if let Some(uri) = click_uri
                    && let Err(e) =
                        crate::infrastructure::external_open::open_uri(&uri, Some(hwnd.0 as isize))
                {
                    // Even if the default browser cannot be opened, the toast is closed. No further
                    // notification is stacked here.
                    log::warn!("failed to open toast click uri {uri}: {e}");
                }
                let _ = KillTimer(Some(hwnd), TOAST_TIMER_ID);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // Rebuild the Box and free it
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState;
                if !state_ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn scale_px(dpi: u32, px: i32) -> i32 {
    px * dpi as i32 / 96
}

/// The width for drawing the message (physical px). The same expression as the width of the text
/// rectangle of `paint_toast`.
fn text_width_px(dpi: u32, high_contrast: bool) -> i32 {
    scale_px(dpi, TOAST_WIDTH)
        - scale_px(dpi, text_left_padding(high_contrast))
        - scale_px(dpi, TOAST_TEXT_RIGHT_PADDING)
}

/// The dimensions of the text measured with wrapping.
#[derive(Clone, Copy, Debug)]
struct MeasuredText {
    /// The height of the whole text wrapped (physical px). 0 for an empty string.
    height: i32,
    /// The height of one line (physical px). The wrapped height is an integer multiple of this
    /// (`text_draw::line_height`).
    line_height: i32,
}

/// The dimensions of `message` wrapped with the same font, width and format as `paint_toast`
/// (#2772).
///
/// There is no window to draw in yet, so it is measured with a screen-compatible memory DC. The
/// font size is decided by `dpi` and does not depend on the DC's resolution (`create_font` builds
/// the height from the DPI).
fn measure_message(message: &str, dpi: u32, high_contrast: bool) -> MeasuredText {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        let font = crate::presentation::theme::typography::create_font(
            crate::presentation::theme::TextStyle::Caption,
            dpi,
            None,
            None,
        );
        let old = SelectObject(hdc, font.into());
        let line_height = crate::presentation::text_draw::line_height(hdc);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: text_width_px(dpi, high_contrast),
            bottom: 0,
        };
        crate::presentation::text_draw::draw_text(
            hdc,
            message,
            &mut rect,
            TOAST_TEXT_FORMAT | DT_CALCRECT,
        );
        SelectObject(hdc, old);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(hdc);
        MeasuredText {
            height: rect.bottom - rect.top,
            line_height,
        }
    }
}

/// The height of the text placed in the window. It is capped at the line limit
/// ([`TOAST_MAX_TEXT_LINES`]). It stops at an integer multiple of the line height, so
/// `DT_EDITCONTROL` never draws the last line cut off halfway.
fn capped_text_height(measured: MeasuredText) -> i32 {
    measured
        .height
        .min(measured.line_height * TOAST_MAX_TEXT_LINES)
}

/// The height of the toast window that holds text of height `text_height` (physical px). The
/// minimum is [`TOAST_HEIGHT`].
fn toast_height(dpi: u32, text_height: i32) -> i32 {
    (text_height + 2 * scale_px(dpi, TOAST_TEXT_VERTICAL_PADDING)).max(scale_px(dpi, TOAST_HEIGHT))
}

fn paint_toast(hwnd: HWND, state: &ToastState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);

        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);

        // Fill the background
        let bg_brush = CreateSolidBrush(state.colors.bg);
        FillRect(hdc, &rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        SetBkMode(hdc, BACKGROUND_MODE(TRANSPARENT.0));
        SetTextColor(hdc, state.colors.text);

        if state.colors.high_contrast {
            // In high contrast the accent bar is not drawn and the kind glyph is placed at its
            // position (#1108). The scheme cannot separate the four kinds by color, so they are
            // told apart by shape.
            let glyph_px = scale_px(state.dpi, TOAST_GLYPH_SIZE);
            let glyph_left = scale_px(state.dpi, TOAST_GLYPH_LEFT_PADDING);
            let mut glyph_rect = RECT {
                left: glyph_left,
                top: 0,
                right: glyph_left + glyph_px,
                bottom: rect.bottom,
            };
            // The HFONT belongs to the cache, so it is not destroyed; only the original font is
            // restored.
            let glyph_font = glyph_icon::icon_font(glyph_icon::round_size(glyph_px));
            let old_glyph_font = SelectObject(hdc, glyph_font.into());
            let mut glyph_buf = [state.kind.glyph(), 0];
            DrawTextW(
                hdc,
                &mut glyph_buf,
                &mut glyph_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old_glyph_font);
        } else {
            // The accent bar at the left edge (already DPI-scaled)
            let accent_w = scale_px(state.dpi, TOAST_ACCENT_WIDTH);
            let accent_rect = RECT {
                left: 0,
                top: 0,
                right: accent_w,
                bottom: rect.bottom,
            };
            let accent_brush = CreateSolidBrush(state.kind.accent_color(&state.colors));
            FillRect(hdc, &accent_rect, accent_brush);
            let _ = DeleteObject(accent_brush.into());
        }

        // The border (1px; FrameRect works in units of 1 logical pixel)
        let border_brush = CreateSolidBrush(state.colors.border);
        FrameRect(hdc, &rect, border_brush);
        let _ = DeleteObject(border_brush.into());

        // Draw the text. A band of the wrapped text (the height `present` measured) is placed at
        // the vertical center of the window — `DT_VCENTER` has no effect on multiple lines
        // (#2772). The width is the same expression as `text_width_px`.
        let text_top = (rect.bottom - state.text_height) / 2;
        let mut text_rect = RECT {
            left: scale_px(state.dpi, text_left_padding(state.colors.high_contrast)),
            top: text_top,
            right: rect.right - scale_px(state.dpi, TOAST_TEXT_RIGHT_PADDING),
            bottom: text_top + state.text_height,
        };

        // A toast of supplementary information uses Caption of the type ramp (Segoe UI Variable
        // Small 12px).
        let h_font = crate::presentation::theme::typography::create_font(
            crate::presentation::theme::TextStyle::Caption,
            state.dpi,
            None,
            None,
        );
        let old_obj = SelectObject(hdc, h_font.into());

        // Pass the slice without the null terminator (DrawTextW requires &mut [u16])
        let text_len = if state.message.last() == Some(&0) {
            state.message.len() - 1
        } else {
            state.message.len()
        };
        let mut text_buf: Vec<u16> = state.message[..text_len].to_vec();
        crate::presentation::text_draw::draw_text_wide(
            hdc,
            &mut text_buf,
            &mut text_rect,
            // Only text stopped at the line limit gets `…` at the end of its last line.
            TOAST_TEXT_FORMAT | DT_END_ELLIPSIS,
        );

        SelectObject(hdc, old_obj);
        let _ = DeleteObject(h_font.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source of this module. The wiring checks (the two below) read it.
    ///
    /// `source_of!` normalizes line breaks to LF (#2039).
    fn source() -> String {
        crate::source_of!("toast_notification.rs")
    }

    /// The part before `#[cfg(test)]` = the production code.
    fn production() -> String {
        let source = source();
        let cut = source
            .find("#[cfg(test)]")
            .expect("the boundary of the test module was not found");
        source[..cut].to_string()
    }

    /// The body of the method that starts with `signature` (up to the next `}` at the same
    /// indentation).
    fn fn_body<'a>(production: &'a str, signature: &str) -> &'a str {
        let at = production.find(signature).unwrap_or_else(|| {
            panic!("the spelling of `{signature}` changed; the wiring check is vacuous")
        });
        let rest = &production[at..];
        let end = rest
            .find("\n    }\n")
            .unwrap_or_else(|| panic!("the end of `{signature}` was not found"));
        &rest[..end]
    }

    fn show_body(production: &str) -> &str {
        fn_body(
            production,
            "    pub fn show(&mut self, options: ToastOptions) {",
        )
    }

    fn flush_body(production: &str) -> &str {
        fn_body(production, "    pub fn flush_pending(&mut self) {")
    }

    /// **The toast window is built only inside `present`, and `present` is called only by `show`
    /// and `flush_pending`** (#1411 / #2200).
    ///
    /// The history (`NotificationHistory`) is stacked at one place, `show`. That premise rests
    /// entirely on `show` being the only route that shows a toast, so if some other place starts
    /// building a `NextFilerToast` window directly, that notification **silently drops out of the
    /// history** (it appears on screen, so there is no clue to notice the omission).
    /// `flush_pending` may call `present` because what it flushes is only `pending`, which `show`
    /// has already stacked.
    #[test]
    fn a_toast_window_is_created_only_inside_present() {
        let production = production();
        let total = production.matches("CreateWindowExW(").count();
        assert_eq!(
            total, 1,
            "there are {total} calls of `CreateWindowExW`. If the places that build a toast \
             window increased, stack the history (#1411) there too, or merge them into `show`"
        );
        assert!(
            fn_body(
                &production,
                "    fn present(&mut self, options: ToastOptions) {"
            )
            .contains("CreateWindowExW("),
            "the only `CreateWindowExW` is outside `present`"
        );
        let callers = production.matches("self.present(").count();
        assert_eq!(
            callers, 2,
            "`present` has {callers} callers (it should be the 2 of `show` and `flush_pending`). \
             If you added one, check that the notifications arriving there are stacked into the \
             history (#1411)"
        );
        assert!(show_body(&production).contains("self.present("));
        assert!(flush_body(&production).contains("self.present("));
    }

    /// **`show` stacks into the history** (#1411).
    ///
    /// Not a single existing test fails if the stacking line is deleted — toasts still appear as
    /// before, and the tests of the ring buffer itself hit `NotificationHistory` directly. The
    /// list always being empty would be noticed only when opened in the running app, so it is
    /// pinned here.
    #[test]
    fn show_records_the_notification_into_the_history() {
        assert!(
            show_body(&production()).contains("self.history.push("),
            "`show` does not push onto the history; the notification history (#1411) always \
             stays empty"
        );
    }

    // ---- Deferral while the main window is hidden (#2200) ----
    //
    // The parent is a `STATIC` window placed off screen (-32000). Even the steps that make it
    // visible again put nothing on screen (the toast is at the parent's lower left = off screen
    // as well). A `WS_EX_TOPMOST` window is not made to flash on the CI screen.

    /// A parent window off screen. Destroyed on `Drop`.
    struct OffscreenParent(HWND);

    impl OffscreenParent {
        fn hidden() -> Self {
            use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;
            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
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
            .expect("cannot build a parent window off screen");
            Self(hwnd)
        }

        fn show(&self) {
            unsafe {
                let _ = ShowWindow(self.0, SW_SHOWNA);
            }
        }

        /// Shows it and then minimizes it (the same result as `SC_MINIMIZE` when storing in the
        /// tray is disabled. `WS_VISIBLE` remains and the rectangle is relative to
        /// `(-32000,-32000)`).
        fn minimized() -> Self {
            use windows::Win32::UI::WindowsAndMessaging::SW_MINIMIZE;
            let parent = Self::hidden();
            parent.show();
            unsafe {
                let _ = ShowWindow(parent.0, SW_MINIMIZE);
            }
            parent
        }

        fn restore(&self) {
            use windows::Win32::UI::WindowsAndMessaging::SW_RESTORE;
            unsafe {
                let _ = ShowWindow(self.0, SW_RESTORE);
            }
        }

        fn rect(&self) -> RECT {
            let mut rect = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.0, &mut rect);
            }
            rect
        }
    }

    impl Drop for OffscreenParent {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    fn manager_for(parent: &OffscreenParent) -> ToastManager {
        ToastManager::new(parent.0, 0, light())
    }

    /// Only a press and release on the toast itself closes it (#3330).
    ///
    /// **Fails when**: a button-up alone closes it — the release of a ▶ press in the tree, made
    /// before the toast appeared under the cursor, closed a device toast at once (seen on a real
    /// device and reproduced with a real mouse) — or when a real click no longer closes it.
    #[test]
    fn only_a_press_on_the_toast_closes_it() {
        use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};
        let parent = OffscreenParent::hidden();
        parent.show();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::error("A208SH is not responding"));
        let toast = *manager
            .active_toasts
            .last()
            .expect("a toast window is built");

        // A point outside the client area (x = -10, y = 0), as `WM_LBUTTONUP` gives it.
        let outside = LPARAM(i32::from(-10i16 as u16) as isize);
        unsafe {
            SendMessageW(toast, WM_LBUTTONUP, None, None);
            assert!(
                IsWindow(Some(toast)).as_bool(),
                "the release of a press made elsewhere closed the toast"
            );
            SendMessageW(toast, WM_LBUTTONDOWN, None, None);
            SendMessageW(toast, WM_LBUTTONUP, None, Some(outside));
            assert!(
                IsWindow(Some(toast)).as_bool(),
                "a press dragged off the toast closed it"
            );
            SendMessageW(toast, WM_LBUTTONUP, None, None);
            assert!(
                IsWindow(Some(toast)).as_bool(),
                "the mark of a press dragged off the toast stayed, so a later release closed it"
            );
            SendMessageW(toast, WM_LBUTTONDOWN, None, None);
            SendMessageW(toast, WM_LBUTTONUP, None, None);
            assert!(
                !IsWindow(Some(toast)).as_bool(),
                "a click on the toast no longer closes it"
            );
        }
    }

    /// If the main window is hidden, no window is built and the toast is held. It is still stacked
    /// into the history (the history dialog can be opened even while stored).
    #[test]
    fn show_holds_the_toast_while_the_parent_is_hidden() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::warning("held"));
        assert!(
            manager.active_toasts.is_empty(),
            "a toast window was built although the main window is hidden (it would float on \
             screen relative to the hidden main window's rectangle)"
        );
        assert_eq!(manager.pending.len(), 1);
        assert_eq!(
            manager.history().newest_first().count(),
            1,
            "the held notification is not in the history"
        );
    }

    /// When the main window is visible again, the held ones are shown in the order they arrived.
    #[test]
    fn flush_presents_held_toasts_in_order_once_the_parent_is_visible() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("first"));
        manager.show(ToastOptions::error("second"));
        assert_eq!(manager.pending.len(), 2);

        parent.show();
        manager.flush_pending();
        assert!(
            manager.pending.is_empty(),
            "held ones remain after flushing"
        );
        assert_eq!(
            manager.active_toasts.len(),
            2,
            "the windows for the held ones were not built"
        );
        // They stack from bottom to top, so the one that arrived first is lower (larger y).
        let ys: Vec<i32> = manager
            .active_toasts
            .iter()
            .map(|&hwnd| {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rect);
                }
                rect.top
            })
            .collect();
        assert!(
            ys[0] > ys[1],
            "not stacked in the order they were held: {ys:?}"
        );
        // While visible, nothing is held.
        manager.show(ToastOptions::success("third"));
        assert!(manager.pending.is_empty());
        assert_eq!(manager.active_toasts.len(), 3);
    }

    /// **When the main window returns to visible it posts a request to flush the held ones, and
    /// the destination of that post calls `flush_pending`** (the wiring of #2200).
    ///
    /// If either goes away, all the unit tests of the deferral still pass — nobody calls
    /// `flush_pending` any more, and the symptom is "a notification that arrived while stored is
    /// never shown even after the window comes back". It cannot be seen without raising a
    /// notification while stored in the running app, so it is pinned here. The `WM_SHOWWINDOW`
    /// arm is the one checked because there are several sides that bring the main window back
    /// (`resident::bring_to_front` / `show_hidden_windows`), and whichever brings it back,
    /// synchronously merges into this message (receive it at one place rather than going around
    /// counting the sides that bring it back).
    #[test]
    fn the_main_window_flushes_held_toasts_when_it_is_shown() {
        let lifecycle = crate::source_of!("../windows/main_window/lifecycle.rs");
        let arm = lifecycle
            .find("        WM_SHOWWINDOW => {")
            .expect("the main window has no `WM_SHOWWINDOW` arm (no signal to flush held toasts)");
        let arm_body = &lifecycle[arm..];
        let end = arm_body.find("\n        }\n").expect("the end of the arm");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("AppMessage::ToastsFlushRequested"),
            "the `WM_SHOWWINDOW` arm does not post `ToastsFlushRequested`"
        );
        assert!(
            arm_body.contains("wparam.0 != 0"),
            "it also posts on the hiding side (`wParam == 0`); harmless but not the intent"
        );

        let handler = crate::source_of!("../windows/main_window/app_messages.rs");
        let arm = handler
            .find("AppMessage::ToastsFlushRequested =>")
            .expect("there is no `ToastsFlushRequested` arm");
        let arm_body = &handler[arm..];
        let end = arm_body
            .find("\n            }\n")
            .expect("the end of the arm");
        assert!(
            arm_body[..end].contains(".flush_pending()"),
            "the `ToastsFlushRequested` arm does not call `flush_pending`"
        );
    }

    /// If it is hidden again between the post and the processing, it keeps holding without
    /// showing.
    #[test]
    fn flush_keeps_holding_while_the_parent_is_still_hidden() {
        let parent = OffscreenParent::hidden();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("held"));
        manager.flush_pending();
        assert_eq!(
            manager.pending.len(),
            1,
            "flushed although the main window is still hidden"
        );
        assert!(manager.active_toasts.is_empty());
    }

    // ---- Deferral while the main window is minimized (#2206) ----
    //
    // If storing in the tray is disabled, `SC_MINIMIZE` minimizes normally. A minimized window
    // moves to `(-32000,-32000)` while keeping `WS_VISIBLE`, so `IsWindowVisible` alone does not
    // put it into deferral, and an owned popup built in the meantime appears off screen while
    // still visible (measurement).

    /// If the main window is minimized, no window is built and the toast is held.
    #[test]
    fn show_holds_the_toast_while_the_parent_is_minimized() {
        let parent = OffscreenParent::minimized();
        assert!(
            unsafe { IsIconic(parent.0).as_bool() },
            "precondition: the parent is not minimized"
        );
        assert!(
            unsafe { IsWindowVisible(parent.0).as_bool() },
            "precondition: `WS_VISIBLE` should remain while minimized (if it did not, the #2200 \
             check would already catch it)"
        );
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::warning("held"));
        assert!(
            manager.active_toasts.is_empty(),
            "a toast window was built although the main window is minimized (it appears off \
             screen relative to `(-32000,-32000)`)"
        );
        assert_eq!(manager.pending.len(), 1);
        assert!(manager.has_pending());
        assert_eq!(
            manager.history().newest_first().count(),
            1,
            "the held notification is not in the history"
        );
    }

    /// While minimized it keeps holding without flushing, and once restored it shows them
    /// relative to the restored rectangle.
    #[test]
    fn flush_presents_held_toasts_once_the_parent_is_restored() {
        let parent = OffscreenParent::minimized();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::info("held"));
        manager.flush_pending();
        assert_eq!(
            manager.pending.len(),
            1,
            "flushed although the main window is still minimized"
        );
        assert!(manager.active_toasts.is_empty());

        parent.restore();
        assert!(!unsafe { IsIconic(parent.0).as_bool() });
        manager.flush_pending();
        assert!(
            manager.pending.is_empty(),
            "held ones remain after the restore"
        );
        assert_eq!(
            manager.active_toasts.len(),
            1,
            "the window for the held one was not built"
        );
        assert!(!manager.has_pending());
        // Inside the restored rectangle (400×300). If built relative to the minimized rectangle
        // (about 237 wide × 39 high), the bottom edge would come about 250px above the parent's
        // bottom edge.
        let parent_rect = parent.rect();
        let mut toast = RECT::default();
        unsafe {
            let _ = GetWindowRect(manager.active_toasts[0], &mut toast);
        }
        assert!(
            toast.left >= parent_rect.left
                && toast.top >= parent_rect.top
                && toast.bottom <= parent_rect.bottom,
            "the toast is outside the restored main window: toast={toast:?} parent={parent_rect:?}"
        );
    }

    /// **The main window also posts a request to flush the held ones when it is restored from
    /// minimized** (the wiring of #2206).
    ///
    /// A restore from minimized does not change `WS_VISIBLE`, so `WM_SHOWWINDOW` does not arrive.
    /// What arrives is `WM_SIZE(SIZE_RESTORED)` (`SIZE_MAXIMIZED` if it was minimized from
    /// maximized), and whether it is restored through the taskbar (`SC_RESTORE`),
    /// `ShowWindow(SW_RESTORE)` (`resident::bring_to_front`) or `SetWindowPlacement`, all of them
    /// merge here (measurement). `WM_SYSCOMMAND(SC_RESTORE)` reaches only the first, so receiving
    /// it there would miss a return through IPC. `WM_SIZE` arrives on every frame even during a
    /// drag resize, so a gate is placed with `has_pending`.
    #[test]
    fn the_main_window_flushes_held_toasts_when_it_is_restored_from_minimized() {
        let layout = crate::source_of!("../windows/main_window/layout.rs");
        let arm = layout.find("        WM_SIZE => {").expect(
            "the main window has no `WM_SIZE` arm (no signal to flush held ones on restore)",
        );
        let arm_body = &layout[arm..];
        let end = arm_body.find("\n        }\n").expect("the end of the arm");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("AppMessage::ToastsFlushRequested"),
            "the `WM_SIZE` arm does not post `ToastsFlushRequested`"
        );
        for needle in ["SIZE_RESTORED", "SIZE_MAXIMIZED", "has_pending()"] {
            assert!(
                arm_body.contains(needle),
                "the posting condition of the `WM_SIZE` arm lacks `{needle}`"
            );
        }
    }
    use crate::presentation::theme::{AccentColors, SystemColors};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    const KINDS: [ToastKind; 4] = [
        ToastKind::Info,
        ToastKind::Success,
        ToastKind::Warning,
        ToastKind::Error,
    ];

    fn light() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT))
    }

    fn dark() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT))
    }

    /// A synthetic system color scheme close to high-contrast black. It does not depend on
    /// `GetSysColor` and looks at the derivation rules only.
    fn high_contrast() -> ToastColors {
        ToastColors::from_tokens(&ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        }))
    }

    /// The identifier of the kind that actually appears on screen. In high contrast it is the glyph
    /// (shape), otherwise the accent (color). It is paired with the branch of `paint_toast` and
    /// directly expresses an implementation that draws only one of them.
    fn discriminator(kind: ToastKind, colors: &ToastColors) -> u32 {
        if colors.high_contrast {
            kind.glyph() as u32
        } else {
            kind.accent_color(colors).0
        }
    }

    #[test]
    fn every_palette_keeps_the_four_kinds_apart() {
        // The core of the acceptance criterion: the distinction of `ToastKind` is not lost even in
        // high contrast.
        for colors in [light(), dark(), high_contrast()] {
            for (i, a) in KINDS.iter().enumerate() {
                for b in &KINDS[i + 1..] {
                    assert_ne!(
                        discriminator(*a, &colors),
                        discriminator(*b, &colors),
                        "with high_contrast={} there is a pair of kinds that cannot be told apart",
                        colors.high_contrast
                    );
                }
            }
        }
    }

    #[test]
    fn high_contrast_gives_up_color_and_leans_on_shape() {
        // In high contrast the four colors collapse to the same value (they must not be relied
        // on).
        let hc = high_contrast();
        assert!(hc.high_contrast);
        for kind in KINDS {
            assert_eq!(kind.accent_color(&hc), hc.info);
        }
        // Conversely, light/dark draw no glyph, so color is the only identifier.
        for colors in [light(), dark()] {
            assert!(!colors.high_contrast);
            for (i, a) in KINDS.iter().enumerate() {
                for b in &KINDS[i + 1..] {
                    assert_ne!(a.accent_color(&colors), b.accent_color(&colors));
                }
            }
        }
    }

    #[test]
    fn every_palette_keeps_the_message_and_frame_visible() {
        for colors in [light(), dark(), high_contrast()] {
            assert_ne!(colors.text, colors.bg, "the text sinks into the background");
            assert_ne!(
                colors.border, colors.bg,
                "the border sinks into the background"
            );
            for kind in KINDS {
                assert_ne!(
                    kind.accent_color(&colors),
                    colors.bg,
                    "the accent sinks into the background"
                );
            }
        }
    }

    #[test]
    fn palette_follows_light_and_dark() {
        // Colors meant for light are not put on a dark background as they are (a dark counterpart
        // must exist).
        let (l, d) = (light(), dark());
        assert_ne!(l.bg, d.bg);
        assert_ne!(l.text, d.text);
        for kind in KINDS {
            assert_ne!(kind.accent_color(&l), kind.accent_color(&d));
        }
    }

    #[test]
    fn high_contrast_makes_room_for_the_kind_glyph() {
        // The margin outside high contrast is as before (accent bar + inner padding).
        assert_eq!(text_left_padding(false), TOAST_TEXT_LEFT_PADDING);
        // In high contrast the text starts beyond the right edge of the glyph (no overlap).
        assert!(text_left_padding(true) >= TOAST_GLYPH_LEFT_PADDING + TOAST_GLYPH_SIZE);
        // A text area remains even after subtracting the left and right margins.
        assert!(text_left_padding(true) + TOAST_TEXT_RIGHT_PADDING < TOAST_WIDTH);
    }

    /// The WPD guidance found cut off at the right edge in the in-app verification of #2758
    /// (#2772). The placeholder is filled with the device name of the real machine.
    fn device_not_connected(locale: &str) -> String {
        crate::presentation::dialogs::layout_constants::ftl_message(
            locale,
            "error-device-not-connected",
        )
        .replace("{$name}", "A208SH")
    }

    /// WPD guidance long enough to wrap to 3 or more lines. Used to check that the window grows.
    fn device_unresponsive(locale: &str) -> String {
        crate::presentation::dialogs::layout_constants::ftl_message(
            locale,
            "error-device-unresponsive",
        )
        .replace("{$name}", "A208SH")
    }

    /// The notice shown while a device listing waits (#3330).
    fn device_wait(locale: &str) -> String {
        crate::presentation::dialogs::layout_constants::ftl_message(locale, "toast-device-wait")
            .replace("{$name}", "A208SH")
    }

    /// The window stays at the minimum height up to 2 lines, grows one line at a time from the 3rd
    /// line, and stops at the line limit (#2772).
    #[test]
    fn toast_height_grows_with_lines_and_stops_at_the_cap() {
        // Caption 12px at 96 DPI is 16px per line (the same order as the measured value of
        // `text_draw::line_height`).
        let line = 16;
        let measured = |lines: i32| MeasuredText {
            height: line * lines,
            line_height: line,
        };
        let height = |lines| toast_height(96, capped_text_height(measured(lines)));
        assert_eq!(
            height(0),
            TOAST_HEIGHT,
            "the minimum height even for an empty string"
        );
        assert_eq!(height(1), TOAST_HEIGHT);
        assert_eq!(
            height(2),
            TOAST_HEIGHT,
            "2 lines fit in the conventional height"
        );
        assert_eq!(height(3), TOAST_HEIGHT + line);
        assert_eq!(
            height(TOAST_MAX_TEXT_LINES),
            line * TOAST_MAX_TEXT_LINES + 2 * TOAST_TEXT_VERTICAL_PADDING
        );
        assert_eq!(
            height(TOAST_MAX_TEXT_LINES + 5),
            height(TOAST_MAX_TEXT_LINES),
            "it keeps growing beyond the line limit"
        );
        // The cap is an integer multiple of the line height — `DT_EDITCONTROL` does not draw the
        // last line cut off halfway.
        assert_eq!(capped_text_height(measured(20)) % line, 0);
    }

    /// **A long error text wraps and the whole text fits in the window** (#2772).
    ///
    /// Measured with the real font. In the old implementation (one line, end abbreviated), the ja
    /// text was cut at `…「ファイル転送」を選ん…`. It first checks that the single-line width
    /// exceeds the text width (= the text does not fit on one line), and then checks that the
    /// whole wrapped text does not reach the limit and fits in the window height.
    #[test]
    fn a_long_error_toast_holds_the_whole_text() {
        for locale in &crate::presentation::dialogs::layout_constants::catalog_locales() {
            for text in [
                device_not_connected(locale),
                device_unresponsive(locale),
                device_wait(locale),
            ] {
                for high_contrast in [false, true] {
                    let width = text_width_px(96, high_contrast);
                    let single_line = unsafe {
                        let hdc = CreateCompatibleDC(None);
                        let font = crate::presentation::theme::typography::create_font(
                            crate::presentation::theme::TextStyle::Caption,
                            96,
                            None,
                            None,
                        );
                        let old = SelectObject(hdc, font.into());
                        let w = crate::presentation::text_draw::measure_width(hdc, &text);
                        SelectObject(hdc, old);
                        let _ = DeleteObject(font.into());
                        let _ = DeleteDC(hdc);
                        w
                    };
                    assert!(
                        single_line > width,
                        "precondition: the {locale} text fits on one line (the check would be \
                         vacuous): {text}"
                    );

                    let measured = measure_message(&text, 96, high_contrast);
                    assert!(
                        measured.height > measured.line_height,
                        "the {locale} text is not wrapped: {measured:?}"
                    );
                    assert_eq!(
                        capped_text_height(measured),
                        measured.height,
                        "the {locale} text reaches the line limit and its end is cut"
                    );
                    assert_eq!(
                        painted_text(&text, capped_text_height(measured), high_contrast),
                        text,
                        "drawing the {locale} text with the drawing side's format abbreviates it \
                         within the measured height"
                    );
                }
            }
        }
        // For text that breaks into 3 or more lines, the window itself grows (up to 2 lines fit in
        // the minimum height).
        for locale in &crate::presentation::dialogs::layout_constants::catalog_locales() {
            let measured = measure_message(&device_unresponsive(locale), 96, false);
            assert!(
                measured.height > 2 * measured.line_height,
                "precondition: error-device-unresponsive in {locale} fits within 2 lines: \
                 {measured:?}"
            );
            assert!(
                toast_height(96, capped_text_height(measured)) > TOAST_HEIGHT,
                "the window did not grow although the {locale} text is 3 or more lines"
            );
        }
    }

    /// The string obtained by actually drawing `text` (at 96 DPI) with the drawing side's format
    /// (`TOAST_TEXT_FORMAT | DT_END_ELLIPSIS`) into a rectangle of width `text_width_px` and
    /// height `height`. The form after abbreviation is taken out with `DT_MODIFYSTRING` — if it is
    /// not abbreviated, `text` is returned as is.
    ///
    /// The window height is measured without `DT_END_ELLIPSIS`, so that the flag does not change
    /// how lines break on the drawing side (no `…` appears within the measured height) can be
    /// checked only here.
    fn painted_text(text: &str, height: i32, high_contrast: bool) -> String {
        use windows::Win32::Graphics::Gdi::{DT_MODIFYSTRING, HDC};
        // windows-rs's `DrawTextW` takes the length from the slice, so it cannot pass the margin
        // of up to 4 characters that `DT_MODIFYSTRING` appends. Call it directly with NUL
        // termination (length -1).
        #[link(name = "user32")]
        unsafe extern "system" {
            #[link_name = "DrawTextW"]
            fn draw_text_w(hdc: HDC, text: *mut u16, len: i32, rect: *mut RECT, format: u32)
            -> i32;
        }
        let mut buf: Vec<u16> = text
            .encode_utf16()
            .chain(std::iter::repeat_n(0, 5))
            .collect();
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = crate::presentation::theme::typography::create_font(
                crate::presentation::theme::TextStyle::Caption,
                96,
                None,
                None,
            );
            let old = SelectObject(hdc, font.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: text_width_px(96, high_contrast),
                bottom: height,
            };
            draw_text_w(
                hdc,
                buf.as_mut_ptr(),
                -1,
                &mut rect,
                (TOAST_TEXT_FORMAT | DT_END_ELLIPSIS | DT_MODIFYSTRING).0,
            );
            SelectObject(hdc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(hdc);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// **Text that does not reach the line limit is not abbreviated on the drawing side. If it
    /// does, the end of the last line becomes `…`** (#2772).
    ///
    /// A long word without spaces may be treated by `DT_END_ELLIPSIS` as "a word protruding that
    /// is not at the end" and cut the line — if the way lines break differs from the measuring
    /// side (which breaks with `DT_EDITCONTROL`), the window grows but the latter half
    /// disappears.
    #[test]
    fn painting_keeps_the_text_unless_it_reaches_the_line_cap() {
        let path = format!(
            r"C:\nf2772-missing\{}\{}\target.txt を開けません",
            "とても長いフォルダー名_".repeat(4),
            "very_long_segment_without_spaces_".repeat(3)
        );
        for high_contrast in [false, true] {
            let measured = measure_message(&path, 96, high_contrast);
            assert!(
                measured.height > 2 * measured.line_height,
                "precondition: the path does not break into 3 or more lines: {measured:?}"
            );
            assert_eq!(capped_text_height(measured), measured.height);
            assert_eq!(
                painted_text(&path, capped_text_height(measured), high_contrast),
                path,
                "text containing a long word without spaces was abbreviated within the measured \
                 height"
            );

            let overflowing = path.repeat(4);
            let measured = measure_message(&overflowing, 96, high_contrast);
            assert!(
                capped_text_height(measured) < measured.height,
                "precondition: it does not reach the line limit"
            );
            let painted = painted_text(&overflowing, capped_text_height(measured), high_contrast);
            // The ellipsis that `DT_MODIFYSTRING` writes back is the ASCII `...` (it shows as `…`
            // on screen; measurement).
            assert!(
                painted != overflowing && painted.ends_with("..."),
                "the last line of text beyond the limit does not end with `…`: {painted}"
            );
        }
    }

    /// **A long word without spaces (a path) also wraps within the width** (#2772).
    ///
    /// With `DT_WORDBREAK` alone the word does not break and protrudes to the right of the
    /// rectangle and is cut (measurement: 574px against a width of 276px). Removing
    /// `DT_EDITCONTROL` from `TOAST_TEXT_FORMAT` makes this fail.
    #[test]
    fn a_long_word_wraps_within_the_text_width() {
        let path = format!(r"C:\very\long\{}.txt を開けません", "a".repeat(120));
        let width = text_width_px(96, true);
        let rect = unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = crate::presentation::theme::typography::create_font(
                crate::presentation::theme::TextStyle::Caption,
                96,
                None,
                None,
            );
            let old = SelectObject(hdc, font.into());
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 0,
            };
            crate::presentation::text_draw::draw_text(
                hdc,
                &path,
                &mut rect,
                TOAST_TEXT_FORMAT | DT_CALCRECT,
            );
            SelectObject(hdc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(hdc);
            rect
        };
        assert!(
            rect.right <= width,
            "the long word exceeded the width {width} and extended to {} (cut at the right edge)",
            rect.right
        );
        assert!(rect.bottom > 0);
    }

    /// **The measuring side and the drawing side use the same format** (#2772).
    ///
    /// The window height is decided by the wrapping of `measure_message`, and the drawing by the
    /// wrapping of `paint_toast`. If only one's format changes, the measured line count and the
    /// drawn line count drift apart and the end falls outside the window — while the tests on the
    /// measuring side stay green.
    #[test]
    fn measuring_and_painting_share_the_text_format() {
        let production = production();
        let measure = fn_body(
            &production,
            "fn measure_message(message: &str, dpi: u32, high_contrast: bool) -> MeasuredText {",
        );
        assert!(measure.contains("TOAST_TEXT_FORMAT | DT_CALCRECT"));
        let paint = fn_body(
            &production,
            "fn paint_toast(hwnd: HWND, state: &ToastState) {",
        );
        assert!(
            paint.contains("TOAST_TEXT_FORMAT | DT_END_ELLIPSIS"),
            "`paint_toast` does not draw with `TOAST_TEXT_FORMAT`"
        );
        assert!(
            !paint.contains("DT_LEFT | DT_SINGLELINE"),
            "`paint_toast` draws the text on a single line (the end of long text turns into `…`)"
        );
    }

    /// **The next toast does not overlap above a tall toast** (#2772).
    ///
    /// If the stacking were counted as "count × a fixed height", the next window would overlap the
    /// upper half of the grown window.
    #[test]
    fn a_taller_toast_pushes_the_next_one_up_by_its_height() {
        let parent = OffscreenParent::hidden();
        parent.show();
        let mut manager = manager_for(&parent);
        manager.show(ToastOptions::error(device_unresponsive("ja")));
        manager.show(ToastOptions::info("short"));
        assert_eq!(manager.active_toasts.len(), 2);
        let rects: Vec<RECT> = manager
            .active_toasts
            .iter()
            .map(|&hwnd| {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rect);
                }
                rect
            })
            .collect();
        let (tall, short) = (rects[0], rects[1]);
        assert!(
            tall.bottom - tall.top > manager.scale(TOAST_HEIGHT),
            "precondition: the window for the long text did not grow: {tall:?}"
        );
        assert_eq!(
            short.bottom - short.top,
            manager.scale(TOAST_HEIGHT),
            "the height of the window for the short text changed"
        );
        assert_eq!(
            tall.top - short.bottom,
            manager.scale(TOAST_SPACING),
            "the second is not stacked on the actual size of the first: tall={tall:?} \
             short={short:?}"
        );
    }

    /// The text of `toast-*` **does not reach the line limit with its fixed part alone** (#2772).
    ///
    /// A toast wraps and grows, so there is no longer a need to fit it on one line (the old
    /// `the_pattern_mark_toasts_fit_on_one_line` checked enumerated keys against one line). The
    /// only remaining way to be cut is the line limit, and it is reached only when the inserted
    /// values (names, paths) are long — whether the text itself eats up the limit is checked over
    /// all `toast-*` keys without enumerating keys.
    ///
    /// The scope is only **values of `toast-*` written on one line**. Values on indented
    /// continuation lines, and `error-*` that appear in toasts (`Recoverable` errors), are out of
    /// scope — which `error-*` appear in toasts cannot be decided from the catalog (the severity
    /// is decided by `AppError::severity`).
    ///
    /// Replacements (`{…}`) are removed before measuring. The width is the high-contrast one
    /// (narrower by the glyph), using the conservative estimate of 7px per half-width character
    /// (`estimated_label_rows`).
    #[test]
    fn every_toast_message_stays_within_the_line_cap() {
        use crate::presentation::dialogs::layout_constants::estimated_label_rows;

        let width = TOAST_WIDTH - text_left_padding(true) - TOAST_TEXT_RIGHT_PADDING;
        for locale in &crate::presentation::dialogs::layout_constants::catalog_locales() {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/i18n")
                .join(locale)
                .join("nextfiler.ftl");
            let catalog = std::fs::read_to_string(&path).expect("cannot read the catalog");
            let mut checked = 0;
            for line in catalog.lines() {
                let Some((key, value)) = line.split_once(" = ") else {
                    continue;
                };
                if !key.starts_with("toast-") {
                    continue;
                }
                let mut fixed = String::new();
                let mut depth = 0;
                for c in value.chars() {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ if depth == 0 => fixed.push(c),
                        _ => {}
                    }
                }
                let rows = estimated_label_rows(&fixed, width);
                assert!(
                    rows <= TOAST_MAX_TEXT_LINES,
                    "{key} in {locale} has {rows} lines in its fixed part alone (with the limit of \
                     {TOAST_MAX_TEXT_LINES} lines the end turns into `…`): {value}"
                );
                checked += 1;
            }
            assert!(
                checked > 100,
                "`toast-*` in {locale} was not picked up ({checked} found)"
            );
        }
    }

    #[test]
    fn kind_glyphs_are_all_distinct() {
        for (i, a) in KINDS.iter().enumerate() {
            for b in &KINDS[i + 1..] {
                assert_ne!(a.glyph(), b.glyph());
            }
        }
    }

    /// The class cursor is an arrow (#1746).
    ///
    /// If `hCursor` is NULL, `DefWindowProc` does not call `SetCursor` at `WM_SETCURSOR`, and the
    /// cursor shape from just before entering this window remains. The toast appears at the lower
    /// left of the window, so its x range can overlap the tree splitter band that shows
    /// `IDC_SIZEWE`. The registered contents of the class are read directly without creating a
    /// window, so neither a parent window nor a timer is needed. The symptom itself is checked in
    /// the in-app verification that carries a real cursor.
    #[test]
    fn toast_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("the toast class is registered");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "unless the class cursor is an arrow, the resize cursor carried in from the tree \
             splitter band remains inside the toast"
        );
    }
}
