use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::constants::layout::{
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_CORNER_RADIUS, TAB_ICON_GAP,
    TAB_ICON_SIZE, TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
};
use crate::presentation::theme::{TabColors, Theme};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BS_SOLID, BeginPaint, BeginPath, BitBlt, CombineRgn, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, EndPath, ExtCreatePen, FillRect, FillRgn, GetDC, GetTextExtentPoint32W, HBRUSH, HDC,
    HFONT, HRGN, LOGBRUSH, LineTo, MoveToEx, PAINTSTRUCT, PS_ENDCAP_SQUARE, PS_GEOMETRIC,
    PS_JOIN_MITER, PS_SOLID, PtInRect, RGN_OR, ReleaseDC, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, StrokePath, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyWindow, DrawIconEx,
    GWLP_ID, GWLP_USERDATA, GetClientRect, GetParent, GetWindowLongPtrW, HICON, HMENU, IDC_ARROW,
    LoadCursorW, RegisterClassExW, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_VISIBLE,
};
use windows::core::w;

struct TabItem {
    caption: String,
    icon: Option<HICON>,
}

#[allow(dead_code)]
struct TabLayout {
    tab_rect: RECT,
    icon_rect: RECT,
    text_rect: RECT,
    close_btn_rect: RECT,
}

/// `wnd_proc` から参照するタブバーの状態。
/// `Box<TabState>` として heap に確保し、生ポインタを `GWLP_USERDATA` に格納する。
struct TabState {
    items: Vec<TabItem>,
    layouts: Vec<TabLayout>,
    selected_index: Option<usize>,
    hovered_tab_index: Option<usize>,
    hovered_close_index: Option<usize>,
    pressed_tab_index: Option<usize>,
    font: HFONT,
    dpi: u32,
    colors: TabColors,
    tracking_mouse: bool,
}

pub struct TabControl {
    handle: HWND,
    state: Box<TabState>,
}

impl TabControl {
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
                lpszClassName: w!("NextfilerTabBar"),
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("NextfilerTabBar"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::new(TabState {
                items: Vec::new(),
                layouts: Vec::new(),
                selected_index: None,
                hovered_tab_index: None,
                hovered_close_index: None,
                pressed_tab_index: None,
                font: HFONT::default(),
                dpi: 96,
                colors: TabColors::default(),
                tracking_mouse: false,
            });

            // 状態への生ポインタを GWLP_USERDATA に格納
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut TabState as isize,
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
            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut TabState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => {
                    // システム側の背景消去を抑止してちらつきを防ぐ
                    LRESULT(1)
                }
                WM_PAINT => {
                    let state = &*state_ptr;

                    let mut client_rect = RECT::default();
                    let _ = GetClientRect(window, &mut client_rect);
                    let width = client_rect.right;
                    let height = client_rect.bottom;

                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(window, &mut ps);

                    // ダブルバッファリング（ちらつき防止）
                    let mem_dc = CreateCompatibleDC(Some(hdc));
                    let bmp = CreateCompatibleBitmap(hdc, width, height);
                    let old_bmp = SelectObject(mem_dc, bmp.into());

                    // 全体背景塗りつぶし
                    let bg_brush = CreateSolidBrush(state.colors.tab_normal_bg);
                    let _ = FillRect(mem_dc, &client_rect, bg_brush);
                    let _ = DeleteObject(bg_brush.into());

                    // 各タブ描画
                    for (i, layout) in state.layouts.iter().enumerate() {
                        if let Some(item) = state.items.get(i) {
                            let is_selected = state.selected_index == Some(i);
                            let is_hovered = state.hovered_tab_index == Some(i);
                            let is_close_hovered = state.hovered_close_index == Some(i);
                            draw_tab(
                                mem_dc,
                                layout,
                                item,
                                is_selected,
                                is_hovered,
                                is_close_hovered,
                                &state.colors,
                                state.font,
                                state.dpi,
                            );
                        }
                    }

                    // mem_dc → hdc にコピー
                    let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
                    SelectObject(mem_dc, old_bmp);
                    let _ = DeleteObject(bmp.into());
                    let _ = DeleteDC(mem_dc);
                    let _ = EndPaint(window, &ps);
                    LRESULT(0)
                }
                WM_MOUSEMOVE => {
                    let state = &mut *state_ptr;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let pt = POINT { x, y };

                    // ホバー中タブを特定
                    let new_tab = state
                        .layouts
                        .iter()
                        .position(|l| PtInRect(&l.tab_rect, pt).as_bool());

                    // ×ボタン上にカーソルがあるか確認
                    let new_close = new_tab.and_then(|i| {
                        if PtInRect(&state.layouts[i].close_btn_rect, pt).as_bool() {
                            Some(i)
                        } else {
                            None
                        }
                    });

                    let changed = state.hovered_tab_index != new_tab
                        || state.hovered_close_index != new_close;

                    if changed {
                        state.hovered_tab_index = new_tab;
                        state.hovered_close_index = new_close;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                            Some(window),
                            None,
                            false,
                        );
                    }

                    // WM_MOUSELEAVE を受け取るためにトラッキング登録
                    if !state.tracking_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: window,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        state.tracking_mouse = true;
                    }

                    DefWindowProcW(window, message, wparam, lparam)
                }
                WM_MOUSELEAVE => {
                    let state = &mut *state_ptr;
                    if state.hovered_tab_index.is_some() || state.hovered_close_index.is_some() {
                        state.hovered_tab_index = None;
                        state.hovered_close_index = None;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                            Some(window),
                            None,
                            false,
                        );
                    }
                    state.tracking_mouse = false;
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    let state = &mut *state_ptr;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let pt = POINT { x, y };
                    state.pressed_tab_index = state
                        .layouts
                        .iter()
                        .position(|l| PtInRect(&l.tab_rect, pt).as_bool());
                    SetCapture(window);
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let _ = ReleaseCapture();
                    let state = &mut *state_ptr;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let pt = POINT { x, y };
                    let released_on = state
                        .layouts
                        .iter()
                        .position(|l| PtInRect(&l.tab_rect, pt).as_bool());

                    if let (Some(pressed), Some(released)) = (state.pressed_tab_index, released_on)
                        && pressed == released
                    {
                        if PtInRect(&state.layouts[pressed].close_btn_rect, pt).as_bool() {
                            // ×ボタンクリック → 親に閉じるメッセージを送信
                            if let Ok(parent) = GetParent(window) {
                                let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                                let pane_idx = if ctrl_id
                                    == crate::presentation::constants::id::TAB_CONTROL_1
                                {
                                    0usize
                                } else {
                                    1usize
                                };
                                let _ = SendMessageW(
                                    parent,
                                    crate::presentation::windows::main_window::WM_APP_CLOSE_TAB,
                                    Some(WPARAM(pane_idx)),
                                    Some(LPARAM(pressed as isize)),
                                );
                            }
                        } else {
                            // タブ選択
                            state.selected_index = Some(pressed);
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(window),
                                None,
                                false,
                            );
                            if let Ok(parent) = GetParent(window) {
                                let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                                let pane_idx = if ctrl_id
                                    == crate::presentation::constants::id::TAB_CONTROL_1
                                {
                                    0usize
                                } else {
                                    1usize
                                };
                                let _ = SendMessageW(
                                    parent,
                                    crate::presentation::windows::main_window::WM_APP_TAB_SELECTED,
                                    Some(WPARAM(pane_idx)),
                                    Some(LPARAM(pressed as isize)),
                                );
                            }
                        }
                    }
                    state.pressed_tab_index = None;
                    LRESULT(0)
                }
                WM_MBUTTONUP => {
                    let state = &*state_ptr;
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let pt = POINT { x, y };
                    let tab_idx = state
                        .layouts
                        .iter()
                        .position(|l| PtInRect(&l.tab_rect, pt).as_bool());
                    if let Some(idx) = tab_idx
                        && let Ok(parent) = GetParent(window)
                    {
                        let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                        let pane_idx =
                            if ctrl_id == crate::presentation::constants::id::TAB_CONTROL_1 {
                                0usize
                            } else {
                                1usize
                            };
                        let _ = SendMessageW(
                            parent,
                            crate::presentation::windows::main_window::WM_APP_CLOSE_TAB,
                            Some(WPARAM(pane_idx)),
                            Some(LPARAM(idx as isize)),
                        );
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    fn scale(&self, px: i32) -> i32 {
        px * self.state.dpi as i32 / 96
    }

    /// キャプション文字列のピクセル幅を計測する。
    /// フォントが未設定の場合は文字数 × 8px (96dpi 基準) を DPI スケールした近似値を返す。
    fn measure_text_width(&self, text: &str) -> i32 {
        if self.state.font.is_invalid() || text.is_empty() {
            return self.scale(text.chars().count() as i32 * 8);
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return self.scale(text.chars().count() as i32 * 8);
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

    /// 全タブのレイアウトを再計算する。
    fn recompute_layout(&mut self) {
        self.state.layouts.clear();

        let tab_h = self.scale(TAB_CONTROL_HEIGHT);
        let left_pad = self.scale(TAB_LEFT_PADDING);
        let right_pad = self.scale(TAB_RIGHT_PADDING);
        let icon_size = self.scale(TAB_ICON_SIZE);
        let icon_gap = self.scale(TAB_ICON_GAP);
        let close_gap = self.scale(TAB_CLOSE_GAP);
        let close_size = self.scale(TAB_CLOSE_BUTTON_SIZE);
        let min_w = self.scale(TAB_MIN_WIDTH);

        let mut cursor_x = 0i32;

        for item in &self.state.items {
            let text_w = self.measure_text_width(&item.caption);
            let tab_w =
                (left_pad + icon_size + icon_gap + text_w + close_gap + close_size + right_pad)
                    .max(min_w);

            let tab_rect = RECT {
                left: cursor_x,
                top: 0,
                right: cursor_x + tab_w,
                bottom: tab_h,
            };

            // アイコン矩形（縦中央揃え）
            let icon_top = (tab_h - icon_size) / 2;
            let icon_rect = RECT {
                left: tab_rect.left + left_pad,
                top: icon_top,
                right: tab_rect.left + left_pad + icon_size,
                bottom: icon_top + icon_size,
            };

            // ×ボタン矩形（縦中央揃え）
            let btn_top = (tab_h - close_size) / 2;
            let close_btn_rect = RECT {
                left: tab_rect.right - right_pad - close_size,
                top: btn_top,
                right: tab_rect.right - right_pad,
                bottom: btn_top + close_size,
            };

            // テキスト矩形（アイコン右端 + icon_gap 〜 ×ボタン左端 - close_gap）
            let text_rect = RECT {
                left: icon_rect.right + icon_gap,
                top: 0,
                right: close_btn_rect.left - close_gap,
                bottom: tab_h,
            };

            self.state.layouts.push(TabLayout {
                tab_rect,
                icon_rect,
                text_rect,
                close_btn_rect,
            });

            cursor_x += tab_w;
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, false);
        }
    }
}

impl TabControlOperation for TabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        self.invalidate();
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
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
        self.invalidate();
    }

    fn insert_tab(&mut self, index: usize, text: &str, icon: Option<HICON>) {
        let insert_at = index.min(self.state.items.len());
        self.state.items.insert(
            insert_at,
            TabItem {
                caption: text.to_owned(),
                icon,
            },
        );
        if let Some(sel) = self.state.selected_index
            && insert_at <= sel
        {
            self.state.selected_index = Some(sel + 1);
        }
        self.recompute_layout();
        self.invalidate();
    }

    fn delete_tab(&mut self, index: usize) {
        if index >= self.state.items.len() {
            return;
        }
        if let Some(icon) = self.state.items[index].icon.take() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            }
        }
        self.state.items.remove(index);
        self.state.selected_index = match self.state.selected_index {
            Some(sel) if sel == index => {
                if self.state.items.is_empty() {
                    None
                } else {
                    Some(sel.saturating_sub(1))
                }
            }
            Some(sel) if sel > index => Some(sel - 1),
            other => other,
        };
        self.recompute_layout();
        self.invalidate();
    }

    fn set_item_text(&mut self, index: usize, text: &str) {
        if let Some(item) = self.state.items.get_mut(index) {
            item.caption = text.to_owned();
            self.recompute_layout();
            self.invalidate();
        }
    }

    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON) {
        if let Some(item) = self.state.items.get_mut(tab_index) {
            if let Some(old) = item.icon.take() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(old);
                }
            }
            item.icon = Some(icon);
            self.recompute_layout();
            self.invalidate();
        }
    }

    fn get_current_sel(&self) -> Option<usize> {
        self.state.selected_index
    }

    fn set_current_sel(&mut self, index: usize) {
        if index < self.state.items.len() {
            self.state.selected_index = Some(index);
            self.invalidate();
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT) {
        self.state.font = font;
        self.state.colors = theme.tab_colors();
        self.recompute_layout();
        self.invalidate();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.recompute_layout();
        self.invalidate();
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        self.state
            .layouts
            .iter()
            .position(|l| unsafe { PtInRect(&l.tab_rect, pt).as_bool() })
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        // GWLP_USERDATA をクリアして、ウィンドウが破棄後に dangling pointer が参照されないようにする
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
        }
        // アイコンを解放
        for item in &mut self.state.items {
            if let Some(icon) = item.icon.take() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
                }
            }
        }
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

/// タブ一枚を GDI で描画する。
///
/// - `is_selected`: 選択中タブ（下辺区切り線を描画しない）
/// - `is_hovered`: ホバー中タブ（背景色を変える）
/// - `is_close_hovered`: ×ボタン上にカーソルあり（ホバー色で描画）
#[allow(clippy::too_many_arguments)]
unsafe fn draw_tab(
    hdc: HDC,
    layout: &TabLayout,
    item: &TabItem,
    is_selected: bool,
    is_hovered: bool,
    is_close_hovered: bool,
    colors: &TabColors,
    font: HFONT,
    dpi: u32,
) {
    unsafe {
        // タブ背景
        let bg_color = if is_selected {
            colors.tab_selected_bg
        } else if is_hovered {
            colors.tab_hover_bg
        } else {
            colors.tab_normal_bg
        };
        let bg_brush = CreateSolidBrush(bg_color);
        if is_selected || is_hovered {
            // 上辺のみ角丸: 角丸リージョン + 下部矩形を OR 合成
            let radius = TAB_CORNER_RADIUS * dpi as i32 / 96;
            let diameter = radius * 2;
            let r = &layout.tab_rect;
            let round_rgn: HRGN =
                CreateRoundRectRgn(r.left, r.top, r.right, r.bottom, diameter, diameter);
            let bottom_rgn: HRGN = CreateRectRgn(r.left, r.bottom - radius, r.right, r.bottom);
            let combined_rgn: HRGN = CreateRectRgn(0, 0, 0, 0);
            let _ = CombineRgn(
                Some(combined_rgn),
                Some(round_rgn),
                Some(bottom_rgn),
                RGN_OR,
            );
            let _ = FillRgn(hdc, combined_rgn, bg_brush);
            let _ = DeleteObject(round_rgn.into());
            let _ = DeleteObject(bottom_rgn.into());
            let _ = DeleteObject(combined_rgn.into());
        } else {
            let _ = FillRect(hdc, &layout.tab_rect, bg_brush);
        }
        let _ = DeleteObject(bg_brush.into());

        // 下辺区切り線（選択中タブには描画しない）
        if !is_selected {
            let sep_pen = CreatePen(PS_SOLID, 1, colors.tab_separator_color);
            let old_pen = SelectObject(hdc, sep_pen.into());
            let _ = MoveToEx(hdc, layout.tab_rect.left, layout.tab_rect.bottom - 1, None);
            let _ = LineTo(hdc, layout.tab_rect.right, layout.tab_rect.bottom - 1);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(sep_pen.into());
        }

        // アイコン描画（#75 で設定されたアイコンがあれば）
        if let Some(icon) = item.icon
            && !icon.is_invalid()
        {
            let icon_w = layout.icon_rect.right - layout.icon_rect.left;
            let icon_h = layout.icon_rect.bottom - layout.icon_rect.top;
            let _ = DrawIconEx(
                hdc,
                layout.icon_rect.left,
                layout.icon_rect.top,
                icon,
                icon_w,
                icon_h,
                0,
                None,
                DI_NORMAL,
            );
        }

        // テキスト描画
        if !font.is_invalid() {
            SelectObject(hdc, font.into());
        }
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, colors.tab_text_color);
        let mut caption_wide: Vec<u16> = item.caption.encode_utf16().collect();
        let mut text_rect = layout.text_rect;
        let _ = DrawTextW(
            hdc,
            &mut caption_wide,
            &mut text_rect,
            DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // ×ボタン描画
        let close_color = if is_close_hovered {
            colors.tab_close_hover_color
        } else {
            colors.tab_close_normal_color
        };
        draw_close_button(hdc, &layout.close_btn_rect, close_color, dpi);
    }
}

/// ×ボタンを 2 本の斜め線で描画する。
unsafe fn draw_close_button(hdc: HDC, rect: &RECT, color: COLORREF, dpi: u32) {
    unsafe {
        // ペン幅: 96dpi で 2px、DPI に比例してスケール
        let pen_width = (dpi as i32 * 2 / 96).max(2);
        let lb = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_SQUARE | PS_JOIN_MITER,
            pen_width as u32,
            &lb,
            None,
        );
        let old_pen = SelectObject(hdc, pen.into());

        let m = (rect.right - rect.left) / 4;
        // BeginPath + StrokePath でパスを定義してから一括描画する。
        // StrokePath は両端を対称に扱うため LineTo exclusive の非対称問題が生じない。
        let _ = BeginPath(hdc);
        let _ = MoveToEx(hdc, rect.left + m, rect.top + m, None);
        let _ = LineTo(hdc, rect.right - m, rect.bottom - m);
        let _ = MoveToEx(hdc, rect.left + m, rect.bottom - m, None);
        let _ = LineTo(hdc, rect.right - m, rect.top + m);
        let _ = EndPath(hdc);
        let _ = StrokePath(hdc);

        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::layout::{
        TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
        TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
    };

    /// HWND を必要としないダミーの TabControl を組み立てるヘルパー。
    fn make_tab_control() -> TabControl {
        TabControl {
            handle: HWND(std::ptr::null_mut()),
            state: Box::new(TabState {
                items: Vec::new(),
                layouts: Vec::new(),
                selected_index: None,
                hovered_tab_index: None,
                hovered_close_index: None,
                pressed_tab_index: None,
                font: HFONT::default(),
                dpi: 96,
                colors: TabColors::default(),
                tracking_mouse: false,
            }),
        }
    }

    #[test]
    fn test_insert_and_layout_single_tab() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Test", None);

        assert_eq!(tc.state.layouts.len(), 1);
        let layout = &tc.state.layouts[0];

        // タブ左端は 0 から始まる
        assert_eq!(layout.tab_rect.left, 0);

        // アイコン矩形の左端 = left_pad
        assert_eq!(layout.icon_rect.left, TAB_LEFT_PADDING);
        assert_eq!(layout.icon_rect.right, TAB_LEFT_PADDING + TAB_ICON_SIZE);

        // テキスト矩形の左端 = アイコン右端 + icon_gap
        assert_eq!(
            layout.text_rect.left,
            TAB_LEFT_PADDING + TAB_ICON_SIZE + TAB_ICON_GAP
        );

        // ×ボタン矩形の右端 = タブ右端 - right_pad
        assert_eq!(
            layout.close_btn_rect.right,
            layout.tab_rect.right - TAB_RIGHT_PADDING
        );

        // テキスト矩形の右端 = ×ボタン左端 - close_gap
        assert_eq!(
            layout.text_rect.right,
            layout.close_btn_rect.left - TAB_CLOSE_GAP
        );

        // タブ高さ
        assert_eq!(layout.tab_rect.bottom, TAB_CONTROL_HEIGHT);
    }

    #[test]
    fn test_tab_min_width_enforced() {
        let mut tc = make_tab_control();
        // 空文字列タブ → text_width ≒ 0 → min_width が適用されるはず
        tc.insert_tab(0, "", None);

        let layout = &tc.state.layouts[0];
        let tab_w = layout.tab_rect.right - layout.tab_rect.left;
        assert!(
            tab_w >= TAB_MIN_WIDTH,
            "tab_w={tab_w} should be >= TAB_MIN_WIDTH={TAB_MIN_WIDTH}"
        );
    }

    #[test]
    fn test_multiple_tabs_adjacent() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab1", None);
        tc.insert_tab(1, "Tab2", None);

        assert_eq!(tc.state.layouts.len(), 2);
        // 2枚目の left = 1枚目の right
        assert_eq!(
            tc.state.layouts[1].tab_rect.left,
            tc.state.layouts[0].tab_rect.right
        );
    }

    #[test]
    fn test_delete_tab_adjusts_selected_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.insert_tab(2, "C", None);
        tc.set_current_sel(2);

        // index=1 を削除 → selected が 2→1 にずれる
        tc.delete_tab(1);
        assert_eq!(tc.state.selected_index, Some(1));
        assert_eq!(tc.state.layouts.len(), 2);
    }

    #[test]
    fn test_delete_selected_tab_falls_back() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.set_current_sel(1);

        // 選択中タブを削除 → 前のタブ(0)へ
        tc.delete_tab(1);
        assert_eq!(tc.state.selected_index, Some(0));
    }

    #[test]
    fn test_hit_test_correct_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab1", None);
        tc.insert_tab(1, "Tab2", None);

        let right_of_first = tc.state.layouts[0].tab_rect.right;
        // 1枚目タブ内の点
        let pt1 = POINT {
            x: right_of_first - 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt1), Some(0));

        // 2枚目タブ内の点
        let pt2 = POINT {
            x: right_of_first + 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt2), Some(1));

        // タブ外
        let pt_out = POINT {
            x: tc.state.layouts[1].tab_rect.right + 10,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt_out), None);
    }

    #[test]
    fn test_set_item_text_recomputes_layout() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        let old_w = tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left;

        tc.set_item_text(0, "Very Long Caption Text");
        let new_w = tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left;

        assert!(new_w > old_w, "longer caption should widen the tab");
    }

    #[test]
    fn test_icon_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let l = &tc.state.layouts[0];
        let icon_h = l.icon_rect.bottom - l.icon_rect.top;
        assert_eq!(icon_h, TAB_ICON_SIZE);
        // 縦中央揃え: top と bottom が tab_rect 内で対称
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_ICON_SIZE) / 2;
        assert_eq!(l.icon_rect.top, expected_top);
    }

    #[test]
    fn test_close_btn_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let l = &tc.state.layouts[0];
        let btn_h = l.close_btn_rect.bottom - l.close_btn_rect.top;
        assert_eq!(btn_h, TAB_CLOSE_BUTTON_SIZE);
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_CLOSE_BUTTON_SIZE) / 2;
        assert_eq!(l.close_btn_rect.top, expected_top);
    }

    #[test]
    fn test_insert_before_selected_shifts_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.set_current_sel(0);

        // 選択中タブ(0) の前に挿入 → selected が 1 にずれる
        tc.insert_tab(0, "B", None);
        assert_eq!(tc.state.selected_index, Some(1));
    }

    #[test]
    fn test_ampersand_in_tab_name_is_stored_as_is() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A&B Project", None);
        assert_eq!(tc.state.items[0].caption, "A&B Project");

        tc.set_item_text(0, "C&D");
        assert_eq!(tc.state.items[0].caption, "C&D");
    }

    #[test]
    fn test_layout_scales_with_dpi() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let w_96 = tc.state.layouts[0].tab_rect.right;

        tc.set_dpi(192); // 200% DPI
        let w_192 = tc.state.layouts[0].tab_rect.right;

        assert_eq!(w_192, w_96 * 2, "200% DPI should double all pixel values");
    }

    #[test]
    fn test_delete_selected_first_tab_promotes_next() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.insert_tab(2, "C", None);
        tc.set_current_sel(0); // A を選択

        // 先頭 A を削除 → B が index=0 に繰り上がり、selected は Some(0) のまま
        tc.delete_tab(0);
        assert_eq!(tc.state.selected_index, Some(0));
        assert_eq!(tc.state.items[0].caption, "B");
    }

    #[test]
    fn test_delete_last_tab_clears_selected() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Only", None);
        tc.set_current_sel(0);
        tc.delete_tab(0);

        assert_eq!(tc.state.selected_index, None);
        assert_eq!(tc.state.layouts.len(), 0);
        assert_eq!(tc.state.items.len(), 0);
    }

    #[test]
    fn test_hit_test_uses_updated_layout_after_dpi_change() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);

        let old_right = tc.state.layouts[0].tab_rect.right;
        tc.set_dpi(192); // 200% DPI
        let new_right = tc.state.layouts[0].tab_rect.right;

        // DPI 2x → タブ幅も 2x のはず
        assert!(new_right > old_right);

        // 旧レイアウト外の点が新レイアウトではタブ内に入る
        let pt = POINT {
            x: old_right + 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt), Some(0));
    }
}
