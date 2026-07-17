//! パンくずバー（#676）。
//!
//! アドレスバー（COMBOBOX）と**同じ矩形に重ねて配置**し、パンくずモードでは本コントロールを、
//! 編集モードでは COMBOBOX を可視にする。Explorer / Files 自身が「パンくず」と「編集ボックス」を
//! 同じ帯の 2 状態として持つ構造に倣ったもので、既存の Omnibar（Filter / Command / Search）が
//! 依存する COMBOBOX の `CBN_*` 通知契約・cue banner・ドロップダウンには一切触れない。
//!
//! 描画・hover 追跡・親への通知は `tab_control`（#75）の流儀に揃える。自前ウィンドウクラスを
//! 登録し、状態は `GWLP_USERDATA` に置いた `Box<BreadcrumbState>` の生ポインタで参照する。

use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::constants::layout::{
    BREADCRUMB_CHEVRON_SIZE, BREADCRUMB_SEGMENT_PADDING, BREADCRUMB_SIDE_PADDING,
};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetTextExtentPoint32W, HBRUSH, HFONT, InvalidateRect, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::WM_SETFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW, WS_CHILD,
    WS_CLIPCHILDREN,
};
use windows::core::w;

mod event_handler;
mod renderer;
mod state;

use state::{BreadcrumbState, SegmentLayout};

/// DPI 換算した帯の左右余白。
fn side_padding(dpi: u32) -> i32 {
    BREADCRUMB_SIDE_PADDING * dpi as i32 / 96
}

/// DPI 換算したシェブロンのセル幅。
fn chevron_cell_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

/// シェブロングリフの描画サイズ。滲まない推奨サイズ（16/20/24/32）へ丸める。
fn chevron_glyph_size(dpi: u32) -> i32 {
    crate::presentation::glyph_icon::round_size(chevron_cell_width(dpi))
}

/// 省略記号（…）に確保する幅。
fn overflow_mark_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

pub struct BreadcrumbBar {
    handle: HWND,
    state: Box<BreadcrumbState>,
}

impl BreadcrumbBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // WM_ERASEBKGND で自前描画するため背景ブラシは null にする
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: w!("NextfilerBreadcrumbBar"),
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            // 既定は非表示。パンくずモードへ入るときに OmnibarController が可視化する。
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("NextfilerBreadcrumbBar"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::new(BreadcrumbState::new());
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut BreadcrumbState as isize,
            );

            Ok(Self { handle, state })
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut BreadcrumbState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => {
                    // システム側の背景消去を抑止してちらつきを防ぐ
                    LRESULT(1)
                }
                WM_PAINT => renderer::paint(window, &*state_ptr),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(
                    &mut *state_ptr,
                    window,
                    message,
                    wparam,
                    lparam,
                ),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(&mut *state_ptr, window),
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// ラベルのピクセル幅を計測する。
    /// フォント未設定時は文字数 × 8px（96dpi 基準）を DPI スケールした近似値を返す。
    fn measure_text_width(&self, text: &str) -> i32 {
        let approx = || text.chars().count() as i32 * 8 * self.state.dpi as i32 / 96;
        if self.state.font.is_invalid() || text.is_empty() {
            return approx();
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return approx();
            }
            let old_obj = SelectObject(dc, self.state.font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old_obj);
            let _ = ReleaseDC(Some(self.handle), dc);
            size.cx
        }
    }

    /// セグメント列のレイアウトを再計算する。
    ///
    /// 幅が足りない場合は**末尾（カレント）を優先**し、先頭側から落として省略記号を出す。
    /// パンくずで最も重要なのは今どこに居るかであり、祖先が溢れてカレントが画面外へ
    /// 押し出されるのが最悪の結果になるため。
    fn recompute_layout(&mut self) {
        self.state.layouts.clear();
        self.state.overflowed = false;

        if self.state.segments.is_empty() || self.state.client_width <= 0 {
            return;
        }

        let dpi = self.state.dpi;
        let side = side_padding(dpi);
        let pad = BREADCRUMB_SEGMENT_PADDING * dpi as i32 / 96;
        let chevron_w = chevron_cell_width(dpi);
        let height = self.client_height();

        // セグメント幅（バックプレート込み）を先に測る
        let seg_widths: Vec<i32> = self
            .state
            .segments
            .iter()
            .map(|s| self.measure_text_width(&s.label) + pad * 2)
            .collect();

        let n = seg_widths.len();
        let avail = self.state.client_width - side * 2;

        // 末尾から順に、入るところまで先頭を伸ばす
        let mut first_visible = 0usize;
        let total: i32 = seg_widths.iter().sum::<i32>() + chevron_w * (n as i32 - 1);
        if total > avail {
            let mark_w = overflow_mark_width(dpi);
            let mut used = 0i32;
            first_visible = n; // 1 つも入らない場合の初期値
            for i in (0..n).rev() {
                // i を足したときの幅（i より後ろにはシェブロンが 1 つ挟まる）
                let add = seg_widths[i] + if i + 1 < n { chevron_w } else { 0 };
                if used + add + mark_w > avail && i != n - 1 {
                    break;
                }
                used += add;
                first_visible = i;
            }
            self.state.overflowed = first_visible > 0;
        }

        let mut cursor_x = side;
        if self.state.overflowed {
            cursor_x += overflow_mark_width(dpi);
        }

        for (i, &seg_w) in seg_widths.iter().enumerate().skip(first_visible) {
            let segment_rect = RECT {
                left: cursor_x,
                top: 0,
                right: cursor_x + seg_w,
                bottom: height,
            };
            let text_rect = RECT {
                left: segment_rect.left + pad,
                top: 0,
                right: segment_rect.right - pad,
                bottom: height,
            };
            cursor_x = segment_rect.right;

            // 末尾セグメントの後ろにはシェブロンを置かない（区切りとしての役割のため）。
            // カレント配下の子を出す末尾シェブロンは #825 の範囲。
            let chevron_rect = if i + 1 < n {
                let r = RECT {
                    left: cursor_x,
                    top: 0,
                    right: cursor_x + chevron_w,
                    bottom: height,
                };
                cursor_x = r.right;
                Some(r)
            } else {
                None
            };

            self.state.layouts.push(SegmentLayout {
                index: i,
                segment_rect,
                text_rect,
                chevron_rect,
            });
        }
    }

    /// 直近のクライアント高さ。`resize` 前は 0 になりうるため既定値で救う。
    fn client_height(&self) -> i32 {
        let mut rect = RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.handle, &mut rect);
        }
        if rect.bottom > 0 {
            rect.bottom
        } else {
            crate::presentation::constants::layout::ADDRESS_BAR_HEIGHT * self.state.dpi as i32 / 96
        }
    }

    fn invalidate_self(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    fn update_layout(&mut self) {
        self.recompute_layout();
        self.invalidate_self();
    }
}

impl BreadcrumbBarOperation for BreadcrumbBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_segments(&mut self, segments: Vec<BreadcrumbSegment>) {
        if self.state.segments == segments {
            // 同じパスでの再描画要求（自動 refresh 等）ではホバーを潰さない
            return;
        }
        self.state.segments = segments;
        self.state.hovered = None;
        self.state.pressed = None;
        self.update_layout();
    }

    fn segment_target(&self, index: usize) -> Option<crate::domain::virtual_path::VirtualPath> {
        self.state.segments.get(index).map(|s| s.target.clone())
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                Some(HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
        self.state.client_width = width;
        self.update_layout();
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT) {
        self.state.font = font;
        self.state.colors = theme.breadcrumb_colors();
        unsafe {
            // 子を持たないため WM_SETFONT の必要はないが、フォント計測との一貫性のため送る
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        self.update_layout();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.update_layout();
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }
}

impl Drop for BreadcrumbBar {
    fn drop(&mut self) {
        unsafe {
            // 破棄後に wnd_proc が dangling な state を触らないよう、先に切り離す
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
    }
}
