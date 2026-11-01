use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::{
    CCS_NORESIZE, SB_GETRECT, SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};

pub struct StatusBar {
    handle: HWND,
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

        Ok(Self { handle })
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
                Some(WPARAM(part | 0x1000)), // 0x1000 = SBT_OWNERDRAW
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
