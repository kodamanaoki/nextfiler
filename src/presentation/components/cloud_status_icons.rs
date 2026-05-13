use std::mem;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, GetBkColor, InvalidateRect,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, SB_GETRECT, TTTOOLINFOW, TOOLTIPS_CLASSW, TOOLTIP_FLAGS, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_SETTOOLINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, DI_FLAGS, DI_NORMAL, DestroyIcon, DestroyWindow, DrawIconEx, HICON,
    SendMessageW, WINDOW_STYLE, WS_EX_TOPMOST, WS_POPUP,
};

use crate::presentation::image_loader::ImageLoader;
use crate::presentation::windows::window_state::WindowServices;

const RES_M365: u16 = 110;
const RES_ODP: u16 = 108;
const RES_GD: u16 = 109;

const ICON_SIZE_DIP: f32 = 16.0;
const ICON_GAP: i32 = 4;
const ICON_MARGIN_RIGHT: i32 = 6;

/// ステータスバー右端に表示するクラウドサービス接続状態アイコン。
/// [0]=M365, [1]=OneDrive Personal, [2]=Google Drive の順で管理する。
pub struct CloudStatusIcons {
    status_bar: HWND,
    icons: [Option<HICON>; 3],
    tooltip: HWND,
    icon_size: i32,
    icon_rects: [RECT; 3],
    connected: [bool; 3],
}

impl CloudStatusIcons {
    pub fn create(parent: HWND, status_bar: HWND, dpi: u32) -> Option<Self> {
        let icon_size = icon_size_px(dpi);
        let icons = load_icons(icon_size as u32);
        let tooltip = unsafe { create_tooltip(parent, status_bar) }?;

        Some(Self {
            status_bar,
            icons,
            tooltip,
            icon_size,
            icon_rects: [RECT::default(); 3],
            connected: [false; 3],
        })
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

    /// 接続状態に応じてアイコン位置・ツールチップを更新し再描画をトリガーする。
    pub fn update_state(&mut self, services: &WindowServices) {
        let connected = [
            is_connected(services.auth_service.as_deref()),
            is_connected(services.onedrive_personal_auth_service.as_deref()),
            is_connected(services.google_drive_auth_service.as_deref()),
        ];

        let part_rect = unsafe { get_part_rect(self.status_bar, 1) };
        if part_rect.right <= part_rect.left {
            self.connected = connected;
            return;
        }

        // アイコン位置を右から左に計算（GD=右端, ODP=中, M365=左）
        let mut x = part_rect.right - ICON_MARGIN_RIGHT;
        let part_h = part_rect.bottom - part_rect.top;
        let y = part_rect.top + (part_h - self.icon_size).max(0) / 2;

        let mut new_rects = [RECT::default(); 3];
        for i in (0..3).rev() {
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

    /// WM_DRAWITEM ハンドラから呼ぶ。
    pub fn draw(&self, dis: *const DRAWITEMSTRUCT) {
        unsafe {
            let dis = &*dis;
            let bk_color = GetBkColor(dis.hDC);
            let brush = CreateSolidBrush(bk_color);
            FillRect(dis.hDC, &dis.rcItem, brush);
            let _ = DeleteObject(brush.into());

            // icon_rects の事前計算に頼らず rcItem から直接位置を算出する。
            // これにより SB_GETRECT が 0 を返すタイミング（セッション復元直後等）でも
            // WM_DRAWITEM 到達時には正しい矩形が dis.rcItem に渡されるため描画できる。
            let part_h = dis.rcItem.bottom - dis.rcItem.top;
            let y = dis.rcItem.top + (part_h - self.icon_size).max(0) / 2;
            let mut x = dis.rcItem.right - ICON_MARGIN_RIGHT;

            for i in (0..3).rev() {
                if self.connected[i] {
                    if let Some(icon) = self.icons[i] {
                        x -= self.icon_size;
                        let _ = DrawIconEx(
                            dis.hDC,
                            x,
                            y,
                            icon,
                            self.icon_size,
                            self.icon_size,
                            0,
                            None,
                            DI_NORMAL,
                        );
                        x -= ICON_GAP;
                    }
                }
            }
        }
    }

    pub fn get_tooltip_hwnd(&self) -> HWND {
        self.tooltip
    }

    fn update_tooltips(&self, services: &WindowServices) {
        let texts = [
            build_tooltip_text(
                services.auth_service.as_deref(),
                |user| crate::fl!("status-m365-connected", user = user),
                || crate::fl!("status-m365-connected-anonymous"),
            ),
            build_tooltip_text(
                services.onedrive_personal_auth_service.as_deref(),
                |user| crate::fl!("status-odp-connected", user = user),
                || crate::fl!("status-odp-connected-anonymous"),
            ),
            build_tooltip_text(
                services.google_drive_auth_service.as_deref(),
                |user| crate::fl!("status-gd-connected", user = user),
                || crate::fl!("status-gd-connected-anonymous"),
            ),
        ];

        for i in 0..3 {
            let text_wide: Vec<u16> = texts[i]
                .encode_utf16()
                .chain(std::iter::once(0u16))
                .collect();
            unsafe {
                let ti = TTTOOLINFOW {
                    cbSize: mem::size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TTF_SUBCLASS,
                    hwnd: self.status_bar,
                    uId: i,
                    rect: self.icon_rects[i],
                    lpszText: windows::core::PWSTR(text_wide.as_ptr() as *mut u16),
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

    // ツール 3 個を事前登録（テキストは update_tooltips で更新）
    let empty: Vec<u16> = vec![0u16];
    for i in 0usize..3 {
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

fn load_icons(size: u32) -> [Option<HICON>; 3] {
    [
        ImageLoader::load_svg_as_hicon(RES_M365, size, size).ok(),
        ImageLoader::load_svg_as_hicon(RES_ODP, size, size).ok(),
        ImageLoader::load_svg_as_hicon(RES_GD, size, size).ok(),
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

// 未使用の型を抑制
#[allow(dead_code)]
const _: DI_FLAGS = DI_FLAGS(0);
#[allow(dead_code)]
const _: TOOLTIP_FLAGS = TOOLTIP_FLAGS(0);
