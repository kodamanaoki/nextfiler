//! Draws the menu bar of the main window in the dark theme (#3504).
//!
//! The OS draws a menu bar light whatever `SetPreferredAppMode` was told — `FORCE_DARK` darkens
//! only the drop-down menus. Before it draws the bar itself, it asks the window with two
//! undocumented messages ([`WM_UAHDRAWMENU`] for the surface, [`WM_UAHDRAWMENUITEM`] for each
//! item), and a window that answers them does its own drawing. Layout, hit testing, keyboard
//! operation and accessibility stay with the OS.
//!
//! In the light theme and in high contrast nothing is answered, so the OS drawing stays
//! (`docs/dev/specs/ui/theme.md` §2.5.3). An OS that does not send the messages also draws the bar
//! as before.
//!
//! The colors are not read from `WindowState`: `DrawMenuBar` sends the messages synchronously, and
//! it is called while `LayoutController::apply_theme_all` holds the state mutably. Every main
//! window runs on the UI thread and shares one `[theme]`, so a thread-local copy is enough.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateSolidBrush, DT_CENTER, DT_HIDEPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, FillRect, GetCurrentObject, GetWindowDC, HDC, OBJ_FONT, ReleaseDC, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_HOTLIGHT, ODS_INACTIVE, ODS_NOACCEL, ODS_SELECTED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DrawMenuBar, GetMenu, GetMenuBarInfo, GetMenuItemInfoW, GetWindowRect, HMENU,
    IsIconic, MENUBARINFO, MENUITEMINFOW, MIIM_STRING, OBJID_MENU, WM_NCACTIVATE, WM_NCPAINT,
};

use crate::presentation::glass_buffer::GlassBuffer;
use crate::presentation::theme::Theme;

/// Asks the window to draw the surface of its menu bar (`lparam` = [`UahMenu`]). Undocumented.
const WM_UAHDRAWMENU: u32 = 0x0091;
/// Asks the window to draw one item of its menu bar (`lparam` = [`UahDrawMenuItem`]).
/// Undocumented.
const WM_UAHDRAWMENUITEM: u32 = 0x0092;

/// The `lparam` of [`WM_UAHDRAWMENU`].
#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    /// A DC in window coordinates.
    hdc: HDC,
    flags: u32,
}

/// The `lparam` of [`WM_UAHDRAWMENUITEM`]. Only the leading members are declared; the item metrics
/// that follow are not used.
#[repr(C)]
struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    menu: UahMenu,
    position: i32,
}

/// The colors of the menu bar in the dark theme. The surface is the one the command bar and the
/// tab bar use, so the bars look continuous.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MenuBarColors {
    bar_bg: COLORREF,
    hover_bg: COLORREF,
    pressed_bg: COLORREF,
    text: COLORREF,
    text_inactive: COLORREF,
    text_disabled: COLORREF,
}

impl MenuBarColors {
    /// `None` = leave the drawing to the OS (light, high contrast).
    fn from_theme(theme: &Theme) -> Option<Self> {
        let tokens = theme.colors();
        theme.is_dark().then_some(Self {
            bar_bg: tokens.solid_background_base,
            hover_bg: tokens.subtle_fill_secondary,
            pressed_bg: tokens.subtle_fill_tertiary,
            text: tokens.text_primary,
            text_inactive: tokens.text_secondary,
            text_disabled: tokens.text_disabled,
        })
    }

    /// The background and the text color of an item in the given `ODS_*` state.
    fn item(&self, state: u32) -> (COLORREF, COLORREF) {
        let has = |flag: u32| state & flag != 0;
        let disabled = has(ODS_GRAYED.0 | ODS_DISABLED.0);
        let bg = if disabled {
            self.bar_bg
        } else if has(ODS_SELECTED.0) {
            self.pressed_bg
        } else if has(ODS_HOTLIGHT.0) {
            self.hover_bg
        } else {
            self.bar_bg
        };
        let text = if disabled {
            self.text_disabled
        } else if has(ODS_INACTIVE.0) {
            self.text_inactive
        } else {
            self.text
        };
        (bg, text)
    }
}

thread_local! {
    static COLORS: Cell<Option<MenuBarColors>> = const { Cell::new(None) };
}

/// Takes the colors from `theme` and redraws the menu bar of `hwnd`.
pub fn apply_theme(hwnd: HWND, theme: &Theme) {
    COLORS.set(MenuBarColors::from_theme(theme));
    // SAFETY: `hwnd` is a window of this thread. A window without a menu bar only fails the call.
    unsafe {
        let _ = DrawMenuBar(hwnd);
    }
}

/// Handles the messages that draw the menu bar. `None` = not handled here.
///
/// # Safety
///
/// `lparam` must be what the OS passed together with `msg`.
pub unsafe fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(
        msg,
        WM_UAHDRAWMENU | WM_UAHDRAWMENUITEM | WM_NCPAINT | WM_NCACTIVATE
    ) {
        return None;
    }
    let colors = COLORS.get()?;
    unsafe {
        match msg {
            WM_UAHDRAWMENU => {
                let menu = (lparam.0 as *const UahMenu).as_ref()?;
                paint_opaque(menu.hdc, &bar_rect(hwnd)?, colors.bar_bg, |_, _| {})?;
                Some(LRESULT(1))
            }
            WM_UAHDRAWMENUITEM => {
                let item = (lparam.0 as *const UahDrawMenuItem).as_ref()?;
                draw_item(item, &colors)?;
                Some(LRESULT(1))
            }
            _ => {
                let result = DefWindowProcW(hwnd, msg, wparam, lparam);
                cover_bottom_line(hwnd, colors.bar_bg);
                Some(result)
            }
        }
    }
}

/// Paints `rect` of `target` opaquely in `color`, then lets `draw` draw on it (the buffer DC, and
/// `rect` moved to its origin).
///
/// The menu bar lies on the frame, where the backdrop (Mica) shows through every pixel whose alpha
/// is not written. A plain `FillRect` on the DC therefore comes out too light (measured: `#202020`
/// became `#404040`), so everything goes through [`GlassBuffer`].
///
/// Returns whether it drew. `None` (no buffer) lets the OS draw instead.
unsafe fn paint_opaque(
    target: HDC,
    rect: &RECT,
    color: COLORREF,
    draw: impl FnOnce(HDC, RECT),
) -> Option<()> {
    let area = RECT {
        left: 0,
        top: 0,
        right: rect.right - rect.left,
        bottom: rect.bottom - rect.top,
    };
    unsafe {
        let buffer = GlassBuffer::begin(target, area.right, area.bottom)?;
        let brush = CreateSolidBrush(color);
        FillRect(buffer.hdc(), &area, brush);
        let _ = DeleteObject(brush.into());
        draw(buffer.hdc(), area);
        buffer.opacify_round_rect(area, 0);
        buffer.commit_at(target, rect.left, rect.top);
        Some(())
    }
}

/// The rectangle of the menu bar in window coordinates.
unsafe fn bar_rect(hwnd: HWND) -> Option<RECT> {
    let mut info = MENUBARINFO {
        cbSize: std::mem::size_of::<MENUBARINFO>() as u32,
        ..Default::default()
    };
    let mut window = RECT::default();
    unsafe {
        GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut info).ok()?;
        GetWindowRect(hwnd, &mut window).ok()?;
    }
    Some(RECT {
        left: info.rcBar.left - window.left,
        top: info.rcBar.top - window.top,
        right: info.rcBar.right - window.left,
        bottom: info.rcBar.bottom - window.top,
    })
}

unsafe fn draw_item(item: &UahDrawMenuItem, colors: &MenuBarColors) -> Option<()> {
    unsafe {
        let state = item.dis.itemState.0;
        let (bg, text_color) = colors.item(state);
        let mut text = item_text(item.menu.hmenu, item.position as u32);
        let mut format = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        if state & ODS_NOACCEL.0 != 0 {
            format |= DT_HIDEPREFIX;
        }
        let target = item.menu.hdc;
        paint_opaque(target, &item.dis.rcItem, bg, |hdc, mut rect| {
            // The OS has selected the menu font into its DC.
            let old_font = SelectObject(hdc, GetCurrentObject(target, OBJ_FONT));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, text_color);
            crate::presentation::text_draw::draw_text_wide(hdc, &mut text, &mut rect, format);
            SelectObject(hdc, old_font);
        })
    }
}

/// The label of the item at `position`, with its `&` and without the terminating NUL. Empty when it
/// has none.
unsafe fn item_text(menu: HMENU, position: u32) -> Vec<u16> {
    let mut info = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING,
        ..Default::default()
    };
    unsafe {
        // The first call returns the length, the second the text.
        if GetMenuItemInfoW(menu, position, true, &mut info).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u16; info.cch as usize + 1];
        info.cch = buf.len() as u32;
        info.dwTypeData = windows::core::PWSTR(buf.as_mut_ptr());
        if GetMenuItemInfoW(menu, position, true, &mut info).is_err() {
            return Vec::new();
        }
        buf.truncate(info.cch as usize);
        buf
    }
}

/// Paints over the light 1px line that the OS draws between the menu bar and the client area. It
/// belongs to the frame, not to the menu bar, so [`WM_UAHDRAWMENU`] does not cover it.
unsafe fn cover_bottom_line(hwnd: HWND, color: COLORREF) {
    unsafe {
        if GetMenu(hwnd).is_invalid() || IsIconic(hwnd).as_bool() {
            return;
        }
        let Some(bar) = bar_rect(hwnd) else { return };
        let (mut window, mut client) = (RECT::default(), POINT::default());
        if GetWindowRect(hwnd, &mut window).is_err() || !ClientToScreen(hwnd, &mut client).as_bool()
        {
            return;
        }
        let client_top = client.y - window.top;
        let hdc = GetWindowDC(Some(hwnd));
        if hdc.is_invalid() {
            return;
        }
        let line = RECT {
            top: client_top - 1,
            bottom: client_top,
            ..bar
        };
        let _ = paint_opaque(hdc, &line, color, |_, _| {});
        ReleaseDC(Some(hwnd), hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ThemeConfig;

    fn colors(mode: &str) -> (Theme, Option<MenuBarColors>) {
        let theme = Theme::new(&Some(ThemeConfig {
            mode: mode.to_string(),
            ..Default::default()
        }));
        let colors = MenuBarColors::from_theme(&theme);
        (theme, colors)
    }

    /// The bar is drawn here exactly when the app is dark — whatever Windows itself uses. Light
    /// (which high contrast also reports) leaves it to the OS.
    #[test]
    fn only_the_dark_theme_draws_the_bar() {
        let (theme, dark) = colors("dark");
        assert_eq!(dark.is_some(), !theme.is_high_contrast());
        assert_eq!(colors("light").1, None);
    }

    /// Each state of an item stays distinguishable, and a disabled item does not react to the mouse.
    #[test]
    fn item_colors_follow_the_state() {
        let c = MenuBarColors {
            bar_bg: COLORREF(1),
            hover_bg: COLORREF(2),
            pressed_bg: COLORREF(3),
            text: COLORREF(4),
            text_inactive: COLORREF(5),
            text_disabled: COLORREF(6),
        };
        assert_eq!(c.item(0), (c.bar_bg, c.text));
        assert_eq!(c.item(ODS_HOTLIGHT.0), (c.hover_bg, c.text));
        assert_eq!(
            c.item(ODS_HOTLIGHT.0 | ODS_SELECTED.0),
            (c.pressed_bg, c.text)
        );
        assert_eq!(c.item(ODS_INACTIVE.0), (c.bar_bg, c.text_inactive));
        assert_eq!(
            c.item(ODS_GRAYED.0 | ODS_HOTLIGHT.0 | ODS_INACTIVE.0),
            (c.bar_bg, c.text_disabled)
        );
    }

    /// An item is drawn in the color of its state and **opaquely**: on the frame, a pixel without
    /// alpha lets the backdrop through and comes out lighter than the token.
    #[test]
    fn an_item_is_drawn_opaquely_with_its_label() {
        use windows::Win32::UI::Controls::ODS_FLAGS;
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreateMenu, DestroyMenu, MF_STRING,
        };
        let white = COLORREF(0x00FF_FFFF);
        let c = MenuBarColors {
            bar_bg: COLORREF(0x0020_2020),
            hover_bg: COLORREF(0x0030_3030),
            pressed_bg: COLORREF(0x0028_2828),
            text: white,
            text_inactive: white,
            text_disabled: white,
        };
        unsafe {
            let menu = CreateMenu().expect("menu");
            AppendMenuW(menu, MF_STRING, 1, windows::core::w!("&File")).expect("item");
            let target = GlassBuffer::begin(HDC::default(), 80, 30).expect("DIB");
            let item = UahDrawMenuItem {
                dis: DRAWITEMSTRUCT {
                    itemState: ODS_FLAGS(ODS_HOTLIGHT.0),
                    rcItem: RECT {
                        left: 10,
                        top: 0,
                        right: 80,
                        bottom: 30,
                    },
                    ..Default::default()
                },
                menu: UahMenu {
                    hmenu: menu,
                    hdc: target.hdc(),
                    flags: 0,
                },
                position: 0,
            };
            COLORS.set(Some(c));
            let handled = handle(
                HWND::default(),
                WM_UAHDRAWMENUITEM,
                WPARAM(0),
                LPARAM(&item as *const _ as isize),
            );
            COLORS.set(None);
            let ignored = handle(
                HWND::default(),
                WM_UAHDRAWMENUITEM,
                WPARAM(0),
                LPARAM(&item as *const _ as isize),
            );
            let corner = target.pixel_for_test(11, 1);
            let outside = target.pixel_for_test(5, 1);
            let lit = (10..80)
                .flat_map(|x| (0..30).map(move |y| (x, y)))
                .filter(|&(x, y)| target.pixel_for_test(x, y).1 > 0x80)
                .count();
            target.commit(HDC::default());
            let _ = DestroyMenu(menu);
            assert!(handled.is_some());
            assert!(ignored.is_none(), "without colors the OS draws");
            assert_eq!(corner, (0x30, 0x30, 0x30, 0xFF));
            assert_eq!(outside, (0, 0, 0, 0), "outside of the item stays");
            assert!(lit > 0, "the label is drawn");
        }
    }
}
