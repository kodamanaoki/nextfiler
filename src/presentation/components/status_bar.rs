//! The status bar (`msctls_statusbar32`).
//!
//! The common control has no dark theme, so in the dark theme [`status_bar_subclass_proc`] draws it
//! (#3504). In the light theme and in high contrast the control draws itself.

use std::cell::Cell;
use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, EndPaint, FillRect, HDC, HFONT, InvalidateRect, PAINTSTRUCT, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    CCS_NORESIZE, DRAWITEMSTRUCT, SB_GETPARTS, SB_GETRECT, SB_GETTEXTLENGTHW, SB_GETTEXTW,
    SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClientRect, GetParent, HMENU, SendMessageW, WINDOW_STYLE, WM_DRAWITEM,
    WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY, WM_PAINT, WM_PRINTCLIENT, WS_CHILD, WS_VISIBLE,
};

use crate::presentation::glass_buffer::GlassBuffer;
use crate::presentation::theme::Theme;

const STATUS_BAR_SUBCLASS_ID: usize = 3504;
/// The type bit of a part that `SB_SETTEXTW` made owner-draw.
const SBT_OWNERDRAW: usize = 0x1000;
/// The left margin of a part's text, the one the common control uses.
const TEXT_MARGIN: i32 = 2;

/// The colors of the status bar in the dark theme. The surface is the one the other bars use.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StatusBarColors {
    bg: COLORREF,
    text: COLORREF,
    /// The top edge and the divider between the parts.
    line: COLORREF,
}

impl StatusBarColors {
    /// `None` = the common control draws itself (light, high contrast).
    fn from_theme(theme: &Theme) -> Option<Self> {
        let tokens = theme.colors();
        theme.is_dark().then_some(Self {
            bg: tokens.solid_background_base,
            text: tokens.text_primary,
            line: tokens.divider_stroke_default,
        })
    }
}

/// Shared by [`StatusBar`] and the subclass procedure, whichever lives longer.
type SharedColors = Rc<Cell<Option<StatusBarColors>>>;

pub struct StatusBar {
    handle: HWND,
    colors: SharedColors,
}

impl StatusBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        // CCS_NORESIZE: without it the status bar repositions itself on its own WM_SIZE to its
        // intrinsic height derived from the font height, and ignores the
        // scale(STATUS_BAR_HEIGHT) the layout specified. The difference becomes a gap against
        // the bottom edge of the list/tree (#817).
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CCS_NORESIZE as u32);
        let handle = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                STATUSCLASSNAMEW,
                windows::core::w!(""),
                style,
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?
        };

        let colors = SharedColors::default();
        let data = Rc::into_raw(colors.clone());
        // SAFETY: `handle` was just created on this thread. The subclass owns the reference in
        // `data` and gives it back on `WM_NCDESTROY`; when it was not installed, it is given back
        // here.
        unsafe {
            if !SetWindowSubclass(
                handle,
                Some(status_bar_subclass_proc),
                STATUS_BAR_SUBCLASS_ID,
                data as usize,
            )
            .as_bool()
            {
                drop(Rc::from_raw(data));
            }
        }

        Ok(Self { handle, colors })
    }

    /// Takes the colors from `theme` and redraws.
    pub fn apply_theme(&self, theme: &Theme) {
        self.colors.set(StatusBarColors::from_theme(theme));
        // SAFETY: a call on a window handle; an invalid one only fails.
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, true);
        }
    }

    /// The surface color while the bar draws itself. `None` = the common control's own.
    pub fn background(&self) -> Option<COLORREF> {
        self.colors.get().map(|c| c.bg)
    }

    pub fn set_parts(&self, widths: &[i32]) {
        unsafe {
            SendMessageW(
                self.handle,
                SB_SETPARTS,
                Some(WPARAM(widths.len())),
                Some(LPARAM(widths.as_ptr() as isize)),
            );
        }
    }

    pub fn set_part_text(&self, part: usize, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                self.handle,
                SB_SETTEXTW,
                Some(WPARAM(part)),
                Some(LPARAM(text_wide.as_ptr() as isize)),
            );
        }
    }

    pub fn set_text(&self, text: &str) {
        self.set_part_text(0, text);
    }

    pub fn set_part_owner_draw(&self, part: usize) {
        unsafe {
            SendMessageW(
                self.handle,
                SB_SETTEXTW,
                Some(WPARAM(part | SBT_OWNERDRAW)),
                Some(LPARAM(0)),
            );
        }
    }

    pub fn get_part_rect(&self, part: usize) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            SendMessageW(
                self.handle,
                SB_GETRECT,
                Some(WPARAM(part)),
                Some(LPARAM(&mut rect as *mut _ as isize)),
            );
        }
        rect
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }
}

impl super::specs::StatusBarOperation for StatusBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_parts(&self, widths: &[i32]) {
        self.set_parts(widths);
    }

    fn set_part_text(&self, part: usize, text: &str) {
        self.set_part_text(part, text);
    }

    fn set_text(&self, text: &str) {
        self.set_text(text);
    }

    fn apply_font(&self, font: windows::Win32::Graphics::Gdi::HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                windows::Win32::UI::WindowsAndMessaging::WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(windows::Win32::Foundation::LPARAM(1)),
            );
        }
    }
}

/// Draws the status bar while [`SharedColors`] holds colors; otherwise passes everything on.
unsafe extern "system" fn status_bar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let shared = data as *const Cell<Option<StatusBarColors>>;
    unsafe {
        if msg == WM_NCDESTROY {
            let _ =
                RemoveWindowSubclass(hwnd, Some(status_bar_subclass_proc), STATUS_BAR_SUBCLASS_ID);
            drop(Rc::from_raw(shared));
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        let Some(colors) = (*shared).get() else {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, hdc, &colors);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_PRINTCLIENT => {
                paint(hwnd, HDC(wparam.0 as *mut _), &colors);
                LRESULT(0)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Draws the whole bar: the surface, the top edge, and each part (its text, or `WM_DRAWITEM` to the
/// parent for an owner-draw part, as the common control does).
unsafe fn paint(hwnd: HWND, target: HDC, colors: &StatusBarColors) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let Some(buffer) = GlassBuffer::begin(target, client.right, client.bottom) else {
            // Without a buffer, at least the surface keeps its color.
            fill(target, &client, colors.bg);
            return;
        };
        let hdc = buffer.hdc();
        fill(hdc, &client, colors.bg);
        fill(
            hdc,
            &RECT {
                bottom: 1,
                ..client
            },
            colors.line,
        );

        let font = HFONT(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut _);
        let old_font = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colors.text);

        let parts = SendMessageW(hwnd, SB_GETPARTS, None, None).0.max(0) as usize;
        for part in 0..parts {
            let mut rect = RECT::default();
            SendMessageW(
                hwnd,
                SB_GETRECT,
                Some(WPARAM(part)),
                Some(LPARAM(&mut rect as *mut _ as isize)),
            );
            if part + 1 < parts {
                let divider = RECT {
                    left: rect.right - 1,
                    ..rect
                };
                fill(hdc, &divider, colors.line);
                rect.right -= 1;
            }
            // Low word = length, high word = the `SBT_*` type.
            let info = SendMessageW(hwnd, SB_GETTEXTLENGTHW, Some(WPARAM(part)), None).0 as usize;
            if (info >> 16) & SBT_OWNERDRAW != 0 {
                let item = DRAWITEMSTRUCT {
                    itemID: part as u32,
                    hwndItem: hwnd,
                    hDC: hdc,
                    rcItem: rect,
                    ..Default::default()
                };
                if let Ok(parent) = GetParent(hwnd) {
                    SendMessageW(
                        parent,
                        WM_DRAWITEM,
                        None,
                        Some(LPARAM(&item as *const _ as isize)),
                    );
                }
            } else {
                let mut text = vec![0u16; (info & 0xFFFF) + 1];
                SendMessageW(
                    hwnd,
                    SB_GETTEXTW,
                    Some(WPARAM(part)),
                    Some(LPARAM(text.as_mut_ptr() as isize)),
                );
                text.pop();
                rect.left += TEXT_MARGIN;
                crate::presentation::text_draw::draw_text_wide(
                    hdc,
                    &mut text,
                    &mut rect,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
        }

        SelectObject(hdc, old_font);
        buffer.opacify_round_rect(client, 0);
        buffer.commit(target);
    }
}

unsafe fn fill(hdc: HDC, rect: &RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, SWP_NOZORDER, SetWindowPos, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    const COLORS: StatusBarColors = StatusBarColors {
        bg: COLORREF(0x0020_2020),
        text: COLORREF(0x00FF_FFFF),
        line: COLORREF(0x0040_4040),
    };
    const W: i32 = 200;
    const H: i32 = 30;

    /// A hidden parent with a status bar of two parts (the second is owner-draw).
    unsafe fn setup() -> (HWND, StatusBar) {
        unsafe {
            let parent = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                400,
                200,
                None,
                None,
                None,
                None,
            )
            .expect("parent");
            let bar = StatusBar::new(parent, 1).expect("status bar");
            SetWindowPos(bar.handle, None, 0, 0, W, H, SWP_NOZORDER).expect("size");
            bar.set_parts(&[150, -1]);
            bar.set_text("12 items");
            bar.set_part_owner_draw(1);
            (parent, bar)
        }
    }

    unsafe fn render(bar: &StatusBar) -> GlassBuffer {
        unsafe {
            let buffer = GlassBuffer::begin(HDC::default(), W, H).expect("DIB");
            SendMessageW(
                bar.handle,
                WM_PRINTCLIENT,
                Some(WPARAM(buffer.hdc().0 as usize)),
                None,
            );
            buffer
        }
    }

    /// With colors, the surface, the top edge and the text are drawn in them; without colors the
    /// common control draws itself again (switching the theme while the app runs).
    #[test]
    fn draws_itself_only_while_it_has_colors() {
        unsafe {
            let (parent, bar) = setup();
            assert_eq!(bar.background(), None);

            bar.colors.set(Some(COLORS));
            assert_eq!(bar.background(), Some(COLORS.bg));
            let dark = render(&bar);
            let surface = dark.pixel_for_test(140, 20);
            let edge = dark.pixel_for_test(140, 0);
            let lit = (0..140)
                .flat_map(|x| (2..H).map(move |y| (x, y)))
                .filter(|&(x, y)| dark.pixel_for_test(x, y).1 > 0x80)
                .count();
            dark.commit(HDC::default());

            bar.colors.set(None);
            let light = render(&bar);
            let own = light.pixel_for_test(140, 20);
            light.commit(HDC::default());
            let _ = DestroyWindow(parent);

            assert_eq!(surface, (0x20, 0x20, 0x20, 0xFF));
            assert_eq!(edge, (0x40, 0x40, 0x40, 0xFF));
            assert!(lit > 0, "the text of part 0 is drawn");
            assert_ne!((own.0, own.1, own.2), (0x20, 0x20, 0x20));
        }
    }

    /// The bar has its own colors exactly while the app is dark; light (which high contrast also
    /// reports) returns it to the common control.
    #[test]
    fn the_theme_decides_who_draws() {
        let theme = |mode: &str| {
            Theme::new(&Some(crate::domain::config::ThemeConfig {
                mode: mode.to_string(),
                ..Default::default()
            }))
        };
        unsafe {
            let (parent, bar) = setup();
            let dark = theme("dark");
            bar.apply_theme(&dark);
            let in_dark = bar.background();
            bar.apply_theme(&theme("light"));
            let in_light = bar.background();
            let _ = DestroyWindow(parent);
            let expected =
                (!dark.is_high_contrast()).then_some(dark.colors().solid_background_base);
            assert_eq!(in_dark, expected);
            assert_eq!(in_light, None);
        }
    }

    /// The parent is asked to draw an owner-draw part (the cloud icons), as the common control
    /// does.
    #[test]
    fn an_owner_draw_part_is_drawn_by_the_parent() {
        unsafe extern "system" fn parent_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _id: usize,
            data: usize,
        ) -> LRESULT {
            unsafe {
                if msg == WM_DRAWITEM {
                    let item = &*(lparam.0 as *const DRAWITEMSTRUCT);
                    let seen = &*(data as *const Cell<Option<(u32, HWND)>>);
                    seen.set(Some((item.itemID, item.hwndItem)));
                    return LRESULT(1);
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
        }
        unsafe {
            let (parent, bar) = setup();
            let seen = Cell::new(None);
            let _ = SetWindowSubclass(parent, Some(parent_proc), 1, &seen as *const _ as usize);
            bar.colors.set(Some(COLORS));
            render(&bar).commit(HDC::default());
            let _ = RemoveWindowSubclass(parent, Some(parent_proc), 1);
            let _ = DestroyWindow(parent);
            assert_eq!(seen.get(), Some((1, bar.handle)));
        }
    }

    /// The colors are released once by the bar and once by the window, in either order.
    #[test]
    fn the_window_gives_the_colors_back() {
        unsafe {
            let (parent, bar) = setup();
            assert_eq!(Rc::strong_count(&bar.colors), 2);
            let _ = DestroyWindow(parent);
            assert_eq!(Rc::strong_count(&bar.colors), 1);
        }
    }
}
