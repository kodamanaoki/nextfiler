use std::mem;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateSolidBrush, DeleteObject, FillRect, GetSysColorBrush, InvalidateRect,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, SB_GETRECT, TOOLTIP_FLAGS, TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW,
    TTM_SETTOOLINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, DI_FLAGS, DI_NORMAL, DestroyIcon, DestroyWindow, DrawIconEx, HICON,
    SendMessageW, WINDOW_STYLE, WS_EX_TOPMOST, WS_POPUP,
};

use crate::domain::auth::ServiceType;
use crate::presentation::image_loader::ImageLoader;
use crate::presentation::windows::window_state::WindowServices;

const RES_M365: u16 = 110;
const RES_ODP: u16 = 108;
const RES_GD: u16 = 109;
const RES_DROPBOX: u16 = 111;
const RES_BOX: u16 = 112;
const RES_PCLOUD: u16 = 118;

/// Number of cloud services managed (= number of icons lined up in the status bar).
/// The single source of truth for the array sizes, the drawing loop and the required-width
/// calculation.
const ICON_COUNT: usize = 6;

const ICON_SIZE_DIP: f32 = 16.0;
const ICON_GAP: i32 = 4;
const ICON_MARGIN_RIGHT: i32 = 5;
/// Margin reserved on the left of the icon group (the gap to the adjacent part).
const ICON_MARGIN_LEFT: i32 = 10;

/// Cloud service connection-state icons shown at the right end of the status bar.
/// They are managed in the order [0]=M365, [1]=OneDrive Personal, [2]=Google Drive, [3]=Dropbox,
/// [4]=Box, [5]=pCloud.
pub struct CloudStatusIcons {
    status_bar: HWND,
    icons: [Option<HICON>; ICON_COUNT],
    tooltip: HWND,
    icon_size: i32,
    icon_rects: [RECT; ICON_COUNT],
    connected: [bool; ICON_COUNT],
    tooltip_texts: [Vec<u16>; ICON_COUNT],
}

impl CloudStatusIcons {
    /// The width (px) needed to line up the connection icons, including the left margin.
    /// The layout side refers to it when it reserves the icon area at the right end of the status
    /// bar. It matches the placement logic of `update_state` (only the icon size is DPI-scaled;
    /// the gap and the margins are not) and follows along when the number of icons
    /// (`ICON_COUNT`) changes.
    pub fn required_width_px(dpi: u32) -> i32 {
        ICON_MARGIN_LEFT
            + ICON_COUNT as i32 * icon_size_px(dpi)
            + (ICON_COUNT as i32 - 1) * ICON_GAP
            + ICON_MARGIN_RIGHT
    }

    pub fn create(parent: HWND, status_bar: HWND, dpi: u32) -> Option<Self> {
        let icon_size = icon_size_px(dpi);
        let icons = load_icons(icon_size as u32);
        let tooltip = unsafe { create_tooltip(parent, status_bar) }?;

        Some(Self {
            status_bar,
            icons,
            tooltip,
            icon_size,
            icon_rects: [RECT::default(); ICON_COUNT],
            connected: [false; ICON_COUNT],
            tooltip_texts: std::array::from_fn(|_| vec![0u16]),
        })
    }

    /// An instance with no status bar, tooltip or icons, for tests that check whether a window
    /// refreshes its connection state (#3141). `update_state` still records `connected`; the
    /// empty status-bar part makes it skip the layout.
    #[cfg(test)]
    pub(crate) fn detached_for_test(connected: [bool; ICON_COUNT]) -> Self {
        Self {
            status_bar: HWND::default(),
            icons: [None; ICON_COUNT],
            tooltip: HWND::default(),
            icon_size: 0,
            icon_rects: [RECT::default(); ICON_COUNT],
            connected,
            tooltip_texts: std::array::from_fn(|_| vec![0u16]),
        }
    }

    /// The connection state of each icon as last refreshed, in the order of the type comment.
    #[cfg(test)]
    pub(crate) fn connected(&self) -> [bool; ICON_COUNT] {
        self.connected
    }

    pub fn on_dpi_change(&mut self, dpi: u32) {
        for icon in self.icons.iter().flatten() {
            unsafe {
                let _ = DestroyIcon(*icon);
            }
        }
        self.icon_size = icon_size_px(dpi);
        self.icons = load_icons(self.icon_size as u32);
    }

    /// Updates the icon positions and tooltips according to the connection state and triggers a
    /// redraw.
    pub fn update_state(&mut self, services: &WindowServices) {
        let connected = [
            is_connected(
                services
                    .auth_services
                    .get(ServiceType::SharePoint)
                    .as_deref(),
            ),
            is_connected(
                services
                    .auth_services
                    .get(ServiceType::OneDrivePersonal)
                    .as_deref(),
            ),
            is_connected(
                services
                    .auth_services
                    .get(ServiceType::GoogleDrive)
                    .as_deref(),
            ),
            is_connected(services.auth_services.get(ServiceType::Dropbox).as_deref()),
            is_connected(services.auth_services.get(ServiceType::Box).as_deref()),
            is_connected(services.auth_services.get(ServiceType::PCloud).as_deref()),
        ];

        let part_rect = unsafe { get_part_rect(self.status_bar, 1) };
        if part_rect.right <= part_rect.left {
            self.connected = connected;
            return;
        }

        // Compute the icon positions from right to left (GD = right end, ODP = middle,
        // M365 = left).
        // SB_GETRECT returns `right` without the size-grip width, so use it as is.
        let mut x = part_rect.right - ICON_MARGIN_RIGHT;
        let part_h = part_rect.bottom - part_rect.top;
        let y = part_rect.top + (part_h - self.icon_size).max(0) / 2;

        let mut new_rects = [RECT::default(); ICON_COUNT];
        for i in (0..ICON_COUNT).rev() {
            if connected[i] {
                x -= self.icon_size;
                new_rects[i] = RECT {
                    left: x,
                    top: y,
                    right: x + self.icon_size,
                    bottom: y + self.icon_size,
                };
                x -= ICON_GAP;
            }
        }
        self.icon_rects = new_rects;
        self.connected = connected;

        self.update_tooltips(services);

        unsafe {
            let _ = InvalidateRect(Some(self.status_bar), None, false);
        }
    }

    /// Called from the WM_DRAWITEM handler. `background` is the surface of the status bar when it
    /// draws itself ([`StatusBar::background`]); `None` = the system color.
    ///
    /// [`StatusBar::background`]: super::status_bar::StatusBar::background
    ///
    /// # Safety
    ///
    /// `dis` must point to a valid `DRAWITEMSTRUCT` for the lifetime of this call.
    pub unsafe fn draw(&self, dis: *const DRAWITEMSTRUCT, background: Option<COLORREF>) {
        unsafe {
            let dis = &*dis;
            if let Some(color) = background {
                let brush = CreateSolidBrush(color);
                FillRect(dis.hDC, &dis.rcItem, brush);
                let _ = DeleteObject(brush.into());
            } else {
                FillRect(dis.hDC, &dis.rcItem, GetSysColorBrush(COLOR_BTNFACE));
            }

            for i in 0..ICON_COUNT {
                if self.connected[i]
                    && let Some(icon) = self.icons[i]
                {
                    let _ = DrawIconEx(
                        dis.hDC,
                        self.icon_rects[i].left,
                        self.icon_rects[i].top,
                        icon,
                        self.icon_size,
                        self.icon_size,
                        0,
                        None,
                        DI_NORMAL,
                    );
                }
            }
        }
    }

    pub fn get_tooltip_hwnd(&self) -> HWND {
        self.tooltip
    }

    fn update_tooltips(&mut self, services: &WindowServices) {
        let texts = [
            build_tooltip_text(
                services
                    .auth_services
                    .get(ServiceType::SharePoint)
                    .as_deref(),
                |user| crate::fl!("status-m365-connected", user = user),
                || crate::fl!("status-m365-connected-anonymous"),
            ),
            build_tooltip_text(
                services
                    .auth_services
                    .get(ServiceType::OneDrivePersonal)
                    .as_deref(),
                |user| crate::fl!("status-odp-connected", user = user),
                || crate::fl!("status-odp-connected-anonymous"),
            ),
            build_tooltip_text(
                services
                    .auth_services
                    .get(ServiceType::GoogleDrive)
                    .as_deref(),
                |user| crate::fl!("status-gd-connected", user = user),
                || crate::fl!("status-gd-connected-anonymous"),
            ),
            build_tooltip_text(
                services.auth_services.get(ServiceType::Dropbox).as_deref(),
                |user| crate::fl!("status-dropbox-connected", user = user),
                || crate::fl!("status-dropbox-connected-anonymous"),
            ),
            build_tooltip_text(
                services.auth_services.get(ServiceType::Box).as_deref(),
                |user| crate::fl!("status-box-connected", user = user),
                || crate::fl!("status-box-connected-anonymous"),
            ),
            build_tooltip_text(
                services.auth_services.get(ServiceType::PCloud).as_deref(),
                |user| crate::fl!("status-pcloud-connected", user = user),
                || crate::fl!("status-pcloud-connected-anonymous"),
            ),
        ];

        for (i, text) in texts.iter().enumerate() {
            self.tooltip_texts[i] = text.encode_utf16().chain(std::iter::once(0u16)).collect();
            unsafe {
                let ti = TTTOOLINFOW {
                    cbSize: mem::size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_SUBCLASS,
                    hwnd: self.status_bar,
                    uId: i,
                    rect: self.icon_rects[i],
                    lpszText: windows::core::PWSTR(self.tooltip_texts[i].as_ptr() as *mut u16),
                    ..Default::default()
                };
                SendMessageW(
                    self.tooltip,
                    TTM_SETTOOLINFOW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&ti as *const _ as isize)),
                );
            }
        }
    }
}

impl Drop for CloudStatusIcons {
    fn drop(&mut self) {
        for icon in self.icons.iter().flatten() {
            unsafe {
                let _ = DestroyIcon(*icon);
            }
        }
        if !self.tooltip.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.tooltip);
            }
        }
    }
}

unsafe fn create_tooltip(parent: HWND, target: HWND) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::CreateWindowExW;

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            None,
            WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(parent),
            None,
            None,
            None,
        )
        .ok()?
    };

    // Pre-register 4 tools (the text is updated in update_tooltips)
    let empty: Vec<u16> = vec![0u16];
    for i in 0usize..ICON_COUNT {
        let ti = TTTOOLINFOW {
            cbSize: mem::size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: target,
            uId: i,
            lpszText: windows::core::PWSTR(empty.as_ptr() as *mut u16),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                hwnd,
                TTM_ADDTOOLW,
                Some(WPARAM(0)),
                Some(LPARAM(&ti as *const _ as isize)),
            );
        }
    }

    Some(hwnd)
}

unsafe fn get_part_rect(status_bar: HWND, part: usize) -> RECT {
    let mut rect = RECT::default();
    unsafe {
        SendMessageW(
            status_bar,
            SB_GETRECT,
            Some(WPARAM(part)),
            Some(LPARAM(&mut rect as *mut _ as isize)),
        );
    }
    rect
}

fn icon_size_px(dpi: u32) -> i32 {
    (ICON_SIZE_DIP * dpi as f32 / 96.0) as i32
}

fn load_icons(size: u32) -> [Option<HICON>; ICON_COUNT] {
    // Cloud brand logos are multicolor, so this is permanently `None` (no monochrome conversion,
    // #1771).
    [
        ImageLoader::load_svg_as_hicon(RES_M365, size, size, None).ok(),
        ImageLoader::load_svg_as_hicon(RES_ODP, size, size, None).ok(),
        ImageLoader::load_svg_as_hicon(RES_GD, size, size, None).ok(),
        ImageLoader::load_svg_as_hicon(RES_DROPBOX, size, size, None).ok(),
        ImageLoader::load_svg_as_hicon(RES_BOX, size, size, None).ok(),
        ImageLoader::load_svg_as_hicon(RES_PCLOUD, size, size, None).ok(),
    ]
}

fn is_connected(auth: Option<&crate::application::auth_service::AuthService>) -> bool {
    auth.map(|a| {
        a.is_authenticated().unwrap_or_else(|e| {
            log::error!("is_authenticated failed: {e}");
            false
        })
    })
    .unwrap_or(false)
}

fn build_tooltip_text(
    auth: Option<&crate::application::auth_service::AuthService>,
    connected_with_user: impl Fn(String) -> String,
    connected_anonymous: impl Fn() -> String,
) -> String {
    if !is_connected(auth) {
        return String::new();
    }
    auth.and_then(|a| {
        a.get_user_display().unwrap_or_else(|e| {
            log::error!("get_user_display failed: {e}");
            None
        })
    })
    .map(connected_with_user)
    .unwrap_or_else(connected_anonymous)
}

// Suppress the unused-type warning
#[allow(dead_code)]
const _: DI_FLAGS = DI_FLAGS(0);
#[allow(dead_code)]
const _: TOOLTIP_FLAGS = TOOLTIP_FLAGS(0);

#[cfg(test)]
mod tests {
    use super::*;
    /// The icon part takes the surface of a status bar that draws itself; otherwise it stays in the
    /// system color.
    #[test]
    fn the_background_follows_the_status_bar() {
        use crate::presentation::glass_buffer::GlassBuffer;
        use windows::Win32::Graphics::Gdi::{GetSysColor, HDC};
        let icons = CloudStatusIcons::detached_for_test([false; ICON_COUNT]);
        // The first three bytes of a pixel are B, G, R.
        let bgr = |c: u32| ((c >> 16) as u8, (c >> 8) as u8, c as u8);
        let system = unsafe { GetSysColor(COLOR_BTNFACE) };
        for (background, expected) in [(Some(COLORREF(0x0010_2030)), 0x0010_2030), (None, system)] {
            unsafe {
                let buffer = GlassBuffer::begin(HDC::default(), 10, 10).expect("DIB");
                let item = DRAWITEMSTRUCT {
                    hDC: buffer.hdc(),
                    rcItem: RECT {
                        left: 0,
                        top: 0,
                        right: 10,
                        bottom: 10,
                    },
                    ..Default::default()
                };
                icons.draw(&item, background);
                let pixel = buffer.pixel_for_test(5, 5);
                buffer.commit(HDC::default());
                assert_eq!((pixel.0, pixel.1, pixel.2), bgr(expected));
            }
        }
    }
}
