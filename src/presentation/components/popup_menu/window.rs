//! The window of the custom popup menu (#853).
//!
//! It has only class registration, creation/destruction and the receivers for `WM_PAINT` /
//! `WM_GETOBJECT`. **The mouse and keyboard do not come here** — [`session`](super::session)
//! handles them directly inside the modal loop (to receive input without taking the focus, the
//! same as the standard menu).

use std::cell::Cell;
use std::sync::Once;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_CALCRECT, DeleteObject, GetDC, HDC, HFONT, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_SAVEBITS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IsWindow, LoadCursorW, RegisterClassW,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WM_DESTROY, WM_ERASEBKGND,
    WM_GETOBJECT, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::layout::{self, ItemMetrics, Metrics, PopupLayout};
use super::{MenuColors, MenuPopupStyle};
use crate::presentation::accessibility::bar::{self, BarSignature};

/// The window class name. It is also used for the liveness check of assistive technology
/// (`bar::is_class`).
pub(crate) const CLASS_NAME: PCWSTR = w!("NextFilerPopupMenu");

/// A private message with which the default action of assistive technology
/// ([`accessible`](super::accessible)) asks the modal loop of [`session`](super::session) to
/// execute an item.
///
/// `wParam` is the display-order index, and the destination HWND is the popup that holds the
/// item. The loop side also verifies that **the destination is one of the levels of this menu**
/// (judging by the message number alone would misbehave when the same number arrives from
/// elsewhere).
pub(crate) const WM_POPUP_INVOKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x0853;

/// A private message with which the supplier ([`LazySubmenuSource`](super::LazySubmenuSource))
/// tells the modal loop that the content of a lazy submenu (#1359) is ready.
///
/// `wParam` is the `key` of the supplier, and the destination is the root popup (the `notify`
/// passed to [`LazySubmenuSource::request`]). The loop side also verifies that the destination is
/// the root.
///
/// [`LazySubmenuSource::request`]: super::LazySubmenuSource::request
pub const WM_POPUP_LAZY_READY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x0854;

static CLASS_ONCE: Once = Once::new();

/// The information of one item needed for drawing. It is copied and held from the model
/// ([`PopupItem`](super::PopupItem)).
///
/// The model is duplicated rather than borrowed because the lifetime of the window can be longer
/// than the borrow of the model (`WM_PAINT` can arrive at any time until destruction). There are
/// at most a few dozen items, so duplication suffices.
pub(crate) struct RenderItem {
    /// The display text.
    pub label: String,
    /// The glyph of the icon column.
    pub glyph: Option<u16>,
    /// Whether it is enabled.
    pub enabled: bool,
    /// Whether it is checked.
    pub checked: bool,
    /// Whether this is a separator line.
    pub separator: bool,
    /// Whether it has a submenu (whether to draw the arrow at the right edge).
    pub has_submenu: bool,
}

impl RenderItem {
    /// Whether this is a selectable item.
    pub fn selectable(&self) -> bool {
        !self.separator && self.enabled
    }
}

/// The state that one popup holds in `GWLP_USERDATA`.
pub(crate) struct PopupWindowState {
    /// The items in display order.
    pub items: Vec<RenderItem>,
    /// The computed layout.
    pub layout: PopupLayout,
    /// The dimension tokens.
    pub metrics: Metrics,
    /// The colors.
    pub colors: MenuColors,
    /// The drawing DPI.
    pub dpi: u32,
    /// The currently selected item (mouse hover and keyboard are expressed with this same single
    /// value).
    pub selected: Cell<Option<usize>>,
    /// The current scroll offset (0..=`layout.max_scroll`).
    pub scroll: Cell<i32>,
    /// The part of the wheel rotation that was less than a pixel (#3385).
    pub wheel_rest: Cell<i32>,
    /// Whether Acrylic (`DWMSBT_TRANSIENTWINDOW`) is in effect. If false, the background is
    /// painted opaque.
    pub acrylic: bool,
    /// Whether the DWM rounded corners are in effect. If false (Windows 10 / high contrast), it is
    /// drawn with square corners.
    pub rounded: bool,
    /// The body font. This state owns and destroys it.
    pub font: HFONT,
    /// The state when a WinEvent was last sent to assistive technology (the same convention as
    /// #1222).
    pub last_a11y: Cell<BarSignature>,
}

impl Drop for PopupWindowState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font.into());
        }
    }
}

/// The state of a live popup. `None` if the class differs (i.e. an HWND reused for another
/// window).
///
/// # Safety
///
/// Use it only in a short scope, on the premise of a single UI thread and no re-entrance.
pub(crate) unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a PopupWindowState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PopupWindowState).as_ref() }
}

/// Measures the text width of the items and builds [`ItemMetrics`].
///
/// # Safety
///
/// `font` must be a valid font.
unsafe fn measure(items: &[RenderItem], font: HFONT) -> Vec<ItemMetrics> {
    unsafe {
        let hdc = GetDC(None);
        let old = SelectObject(hdc, font.into());
        let measured = items
            .iter()
            .map(|item| {
                let (mut width, mut shortcut_width) = (0, 0);
                if !item.separator && !item.label.is_empty() {
                    // The text and the shortcut notation are drawn separately, so they are measured
                    // separately (#2372).
                    let (name, keys) = layout::split_shortcut(&item.label);
                    width = text_width(hdc, name);
                    shortcut_width = keys.map_or(0, |k| text_width(hdc, k));
                }
                ItemMetrics {
                    separator: item.separator,
                    has_submenu: item.has_submenu,
                    text_width: width,
                    shortcut_width,
                }
            })
            .collect();
        SelectObject(hdc, old);
        ReleaseDC(None, hdc);
        measured
    }
}

/// The width (device px) when `text` is drawn. It is measured with the same flags as drawing
/// ([`LABEL_TEXT_FLAGS`](super::LABEL_TEXT_FLAGS)).
///
/// # Safety
///
/// `hdc` must already have the font used for drawing selected.
pub(crate) unsafe fn text_width(hdc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut rc = RECT::default();
    unsafe {
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rc,
            DRAW_TEXT_FORMAT(DT_CALCRECT.0 | super::LABEL_TEXT_FLAGS),
        );
    }
    rc.right - rc.left
}

/// Creates a popup (left hidden). The return value is the HWND and the decided width and height
/// of the window.
///
/// The caller gives the position with [`show_at`] (placement depends on the work area and the
/// position of the parent).
///
/// # Safety
///
/// Call it from the UI thread with a valid `owner`.
pub(crate) unsafe fn create(
    owner: HWND,
    items: Vec<RenderItem>,
    style: MenuPopupStyle,
    max_height: i32,
) -> Option<(HWND, i32, i32)> {
    let colors = MenuColors::from_tokens(&style.tokens);
    let metrics = Metrics::for_dpi(style.dpi);
    let font = crate::presentation::theme::create_menu_font(style.dpi).ok()?;
    let measured = unsafe { measure(&items, font) };
    let popup_layout = layout::compute_layout(&measured, metrics, max_height);
    let (width, height) = (popup_layout.width, popup_layout.height);

    ensure_class_registered();
    // The window title becomes the container name for assistive technology as it is (`get_accName`
    // of `bar` queries `WM_GETTEXT`). It does not appear visually (it is a popup without a
    // frame).
    let title = windows::core::HSTRING::from(crate::fl!("acc-name-menu"));
    let created = unsafe {
        CreateWindowExW(
            // Does not take the focus (`WS_EX_NOACTIVATE`). As with the standard menu, even while
            // open the keyboard focus stays with the caller, and the modal loop intercepts the
            // input.
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            width,
            height,
            Some(owner),
            None,
            None,
            None,
        )
    };
    // The ownership of the font passes to [`PopupWindowState`] below this point. If we give up
    // here, we release it ourselves (the caller falls back to the standard menu, so this route can
    // be taken on every menu display).
    let Ok(hwnd) = created else {
        unsafe {
            let _ = DeleteObject(font.into());
        }
        return None;
    };

    // In high contrast, neither rounded corners nor Acrylic are applied (the convention of #905;
    // shading of surfaces and translucency break a palette built from the two values "visible /
    // invisible").
    //
    // The high contrast decision for Acrylic is held by `style.backdrop`
    // (`Theme::backdrop_requested`), folded together with the manual setting (#1421). If it were
    // also checked here with `colors.high_contrast`, the condition would split when only one of
    // them is fixed.
    let rounded = !colors.high_contrast && apply_round_corners(hwnd);
    apply_dark_mode(hwnd, style.dark);
    let acrylic = style.backdrop && apply_acrylic(hwnd);

    let state = Box::new(PopupWindowState {
        items,
        layout: popup_layout,
        metrics,
        colors,
        dpi: style.dpi,
        selected: Cell::new(None),
        scroll: Cell::new(0),
        wheel_rest: Cell::new(0),
        acrylic,
        rounded,
        font,
        last_a11y: Cell::new(BarSignature::default()),
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    }
    Some((hwnd, width, height))
}

/// Places the popup at `(x, y)` (screen coordinates) and shows it. The focus is not moved.
///
/// # Safety
///
/// Pass a valid HWND returned by [`create`].
pub(crate) unsafe fn show_at(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Closes the popup. The state is released at `WM_DESTROY`.
///
/// # Safety
///
/// Pass an HWND returned by [`create`].
pub(crate) unsafe fn destroy(hwnd: HWND) {
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Requests a redraw (when the selection or scroll changes).
///
/// # Safety
///
/// Pass a valid HWND.
pub(crate) unsafe fn refresh(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
    }
}

/// Requests the Windows 11 rounded corners (8px = `DWMWCP_ROUND`).
///
/// The body of Issue #853 names `DWMWCP_ROUNDSMALL`, but that one is 4px and does not match the
/// measurement of the context menu (8px). We took the acceptance criterion "rounded corners 8px"
/// and used `DWMWCP_ROUND`. On Windows 10 and earlier the attribute is unknown and simply fails
/// (the corners stay square = the same look as the standard menu of that time).
fn apply_round_corners(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let pref = DWMWCP_ROUND;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        )
    }
    .is_ok()
}

/// Aligns the DWM light/dark of this window with the effective theme.
///
/// **The look of Acrylic is decided by this.** Whether the DWM draws the material of
/// `DWMSBT_TRANSIENTWINDOW` light or dark depends on `DWMWA_USE_IMMERSIVE_DARK_MODE` and has
/// nothing to do with the app's color tokens. Without setting it, the material stays light even
/// under the dark theme, so text in `text_primary` (white) sits on a bright background and
/// becomes almost unreadable (confirmed on a real machine: white text on a `#D3D3D3`
/// background). **Call it before applying Acrylic.**
fn apply_dark_mode(hwnd: HWND, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    // The attribute is a BOOL (4 bytes). Pass 0/1 as an i32.
    let value: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

/// Requests Acrylic (`DWMSBT_TRANSIENTWINDOW`).
///
/// A backdrop material dedicated to transient surfaces; it is the official specification for
/// popups. Setting the attribute alone leaves no place for the material to appear (the
/// non-client area), so it takes effect only when **the frame is extended over the whole client
/// area**. If either fails, it falls to the side that draws opaque.
fn apply_acrylic(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;

    let backdrop = DWMSBT_TRANSIENTWINDOW;
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_err()
        {
            return false;
        }
        // -1 is "sheet of glass" = the specification that makes the whole client area the extended
        // frame.
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok()
    }
}

fn ensure_class_registered() {
    CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // The shadow and the background save are the same as the standard menu (the background
            // is not made to be redrawn on every open/close).
            style: CS_DROPSHADOW | CS_SAVEBITS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // The class cursor (#1741). A window whose `hCursor` is NULL declares "the cursor
            // stays in its previous shape", and `DefWindowProc` sets nothing at `WM_SETCURSOR`.
            //
            // **But this by itself does not fix the symptom of #1741.** The mouse is
            // `SetCapture`d to this window, so `WM_SETCURSOR` does not come in the first place
            // (measured: in the control with only this added, the cursor stayed the
            // column-resize cursor even when the real cursor was moved over the menu), and
            // `DefWindowProc` has no chance to consult it. What fixes it is the `SetCursor` that
            // `menu_builder::show_popup` calls right before opening, and what pins it is also
            // that side of `tests/popup_state_borrow_test.rs`.
            // Even so, it is not left NULL — when this window receives `WM_SETCURSOR` with the
            // capture released, there would be nothing to fall back to.
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            // `WM_PAINT` paints the background completely in one buffer. Erasing it here would
            // flicker.
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                super::render::paint(hwnd);
                LRESULT(0)
            }
            WM_GETOBJECT if bar::is_client_object(lparam) => {
                super::accessible::on_get_object(hwnd, wparam)
            }
            WM_DESTROY => {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut PopupWindowState;
                if !ptr.is_null() {
                    drop(Box::from_raw(ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    /// The class cursor is an arrow (#1741).
    ///
    /// A window whose `hCursor` is NULL declares "the cursor stays in its previous shape"
    /// (`DefWindowProc` sets nothing at `WM_SETCURSOR`). **What fixes the symptom of #1741 is not
    /// this but the `SetCursor` in `menu_builder::show_popup`** (`WM_SETCURSOR` does not come
    /// during capture, so this is not consulted), and that side is pinned by
    /// `tests/popup_state_borrow_test.rs`. This check only looks at whether the declaration has
    /// not disappeared. It reads the registered content of the class directly without creating a
    /// window, so neither a theme nor an owner window is needed.
    #[test]
    fn popup_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("the popup class is registered");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "unless the class cursor is an arrow, the cursor shape from just before opening stays \
             for as long as the popup is shown"
        );
    }
}
