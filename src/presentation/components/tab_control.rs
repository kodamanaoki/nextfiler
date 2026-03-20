pub mod close_button;

use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::constants::layout::{
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
    TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, GetDC, GetTextExtentPoint32W, HBRUSH, HFONT, PtInRect, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, HICON, HMENU,
    IDC_ARROW, LoadCursorW, RegisterClassExW, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
    WINDOW_STYLE, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_VISIBLE,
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

pub struct TabControl {
    handle: HWND,
    dpi: u32,
    font: HFONT,
    items: Vec<TabItem>,
    layouts: Vec<TabLayout>,
    selected_index: Option<usize>,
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
                hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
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

            Ok(Self {
                handle,
                dpi: 96,
                font: HFONT::default(),
                items: Vec::new(),
                layouts: Vec::new(),
                selected_index: None,
            })
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    fn scale(&self, px: i32) -> i32 {
        px * self.dpi as i32 / 96
    }

    /// キャプション文字列のピクセル幅を計測する。
    /// フォントが未設定の場合は文字数 × 8px の近似値を返す。
    fn measure_text_width(&self, text: &str) -> i32 {
        if self.font.is_invalid() || text.is_empty() {
            return text.chars().count() as i32 * 8;
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return text.chars().count() as i32 * 8;
            }
            let old_obj = SelectObject(dc, self.font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old_obj);
            let _ = ReleaseDC(Some(self.handle), dc);
            size.cx
        }
    }

    /// 全タブのレイアウトを再計算する。
    fn recompute_layout(&mut self) {
        self.layouts.clear();

        let tab_h = self.scale(TAB_CONTROL_HEIGHT);
        let left_pad = self.scale(TAB_LEFT_PADDING);
        let right_pad = self.scale(TAB_RIGHT_PADDING);
        let icon_size = self.scale(TAB_ICON_SIZE);
        let icon_gap = self.scale(TAB_ICON_GAP);
        let close_gap = self.scale(TAB_CLOSE_GAP);
        let close_size = self.scale(TAB_CLOSE_BUTTON_SIZE);
        let min_w = self.scale(TAB_MIN_WIDTH);

        let mut cursor_x = 0i32;

        for item in &self.items {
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

            self.layouts.push(TabLayout {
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
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
        }
    }
}

impl TabControlOperation for TabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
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
        // レイアウト再計算は &mut self が必要なため、resize 後は呼び出し元が
        // set_current_sel 等でトリガーするか、WM_SIZE で self_mut を取得して行う。
        // 現 trait シグネチャは &self のため、ここでは InvalidateRect のみ行う。
        self.invalidate();
    }

    fn insert_tab(&self, _index: usize, _text: &str, _icon: Option<HICON>) {
        // &mut self が必要な操作のため、TabControl を内部可変にする必要がある。
        // 現フェーズでは trait が &self を要求するため、
        // 呼び出し元は Box<dyn TabControlOperation> ではなく TabControl を直接保持して
        // insert_tab_mut を使うか、後のフェーズで trait を &mut self に変更する。
        // → Issue#80 では内部可変性 (UnsafeCell / RefCell) を使って対処する。
    }

    fn delete_tab(&self, _index: usize) {}

    fn set_item_text(&self, _index: usize, _text: &str) {}

    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON) {
        if let Some(item) = self.items.get_mut(tab_index) {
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
        self.selected_index
    }

    fn set_current_sel(&self, _index: usize) {
        // &self のため直接書き込めない。後フェーズで対処。
        self.invalidate();
    }

    fn apply_font(&self, _font: HFONT) {
        // &self のため直接書き込めない。後フェーズで対処。
    }

    fn apply_theme(&mut self, _theme: &crate::presentation::theme::Theme, font: HFONT) {
        self.font = font;
        self.recompute_layout();
        self.invalidate();
    }

    fn set_padding(&self, _horizontal: i32, _vertical: i32) {}

    fn remove_close_button(&mut self, _tab_index: usize) {}

    fn update_close_button_positions(&self) {}

    fn add_close_button(&mut self, _tab_index: usize) {}

    fn get_tab_index_from_close_button(&self, _button_handle: HWND) -> Option<usize> {
        None
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        self.layouts
            .iter()
            .position(|l| unsafe { PtInRect(&l.tab_rect, pt).as_bool() })
    }
}

// &mut self が必要な操作を直接呼び出すための拡張メソッド群。
// trait シグネチャが &self の場合の回避策として提供する。
impl TabControl {
    pub fn insert_tab_mut(&mut self, index: usize, text: &str, icon: Option<HICON>) {
        let insert_at = index.min(self.items.len());
        self.items.insert(
            insert_at,
            TabItem {
                caption: text.to_owned(),
                icon,
            },
        );
        // selected_index を挿入位置より後ろにずらす
        if let Some(sel) = self.selected_index
            && insert_at <= sel
        {
            self.selected_index = Some(sel + 1);
        }
        self.recompute_layout();
        self.invalidate();
    }

    pub fn delete_tab_mut(&mut self, index: usize) {
        if index >= self.items.len() {
            return;
        }
        if let Some(icon) = self.items[index].icon.take() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            }
        }
        self.items.remove(index);
        self.selected_index = match self.selected_index {
            Some(sel) if sel == index => {
                if self.items.is_empty() {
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

    pub fn set_item_text_mut(&mut self, index: usize, text: &str) {
        if let Some(item) = self.items.get_mut(index) {
            item.caption = text.to_owned();
            self.recompute_layout();
            self.invalidate();
        }
    }

    pub fn set_current_sel_mut(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected_index = Some(index);
            self.invalidate();
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        self.recompute_layout();
        self.invalidate();
    }

    pub fn resize_mut(&mut self, x: i32, y: i32, width: i32, height: i32) {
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
        self.recompute_layout();
        self.invalidate();
    }

    /// テスト向け: layouts への読み取りアクセスを提供する。
    #[cfg(test)]
    fn layouts(&self) -> &[TabLayout] {
        &self.layouts
    }

    /// テスト向け: measure_text_width の公開ラッパー。
    #[cfg(test)]
    fn measure_text_width_pub(&self, text: &str) -> i32 {
        self.measure_text_width(text)
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        // アイコンを解放
        for item in &mut self.items {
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
            dpi: 96,
            font: HFONT::default(),
            items: Vec::new(),
            layouts: Vec::new(),
            selected_index: None,
        }
    }

    #[test]
    fn test_insert_and_layout_single_tab() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "Test", None);

        assert_eq!(tc.layouts.len(), 1);
        let layout = &tc.layouts[0];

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
        tc.insert_tab_mut(0, "", None);

        let layout = &tc.layouts[0];
        let tab_w = layout.tab_rect.right - layout.tab_rect.left;
        assert!(
            tab_w >= TAB_MIN_WIDTH,
            "tab_w={tab_w} should be >= TAB_MIN_WIDTH={TAB_MIN_WIDTH}"
        );
    }

    #[test]
    fn test_multiple_tabs_adjacent() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "Tab1", None);
        tc.insert_tab_mut(1, "Tab2", None);

        assert_eq!(tc.layouts.len(), 2);
        // 2枚目の left = 1枚目の right
        assert_eq!(tc.layouts[1].tab_rect.left, tc.layouts[0].tab_rect.right);
    }

    #[test]
    fn test_delete_tab_adjusts_selected_index() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "A", None);
        tc.insert_tab_mut(1, "B", None);
        tc.insert_tab_mut(2, "C", None);
        tc.set_current_sel_mut(2);

        // index=1 を削除 → selected が 2→1 にずれる
        tc.delete_tab_mut(1);
        assert_eq!(tc.selected_index, Some(1));
        assert_eq!(tc.layouts.len(), 2);
    }

    #[test]
    fn test_delete_selected_tab_falls_back() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "A", None);
        tc.insert_tab_mut(1, "B", None);
        tc.set_current_sel_mut(1);

        // 選択中タブを削除 → 前のタブ(0)へ
        tc.delete_tab_mut(1);
        assert_eq!(tc.selected_index, Some(0));
    }

    #[test]
    fn test_hit_test_correct_index() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "Tab1", None);
        tc.insert_tab_mut(1, "Tab2", None);

        let right_of_first = tc.layouts[0].tab_rect.right;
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
            x: tc.layouts[1].tab_rect.right + 10,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt_out), None);
    }

    #[test]
    fn test_set_item_text_recomputes_layout() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "A", None);
        let old_w = tc.layouts[0].tab_rect.right - tc.layouts[0].tab_rect.left;

        tc.set_item_text_mut(0, "Very Long Caption Text");
        let new_w = tc.layouts[0].tab_rect.right - tc.layouts[0].tab_rect.left;

        assert!(new_w > old_w, "longer caption should widen the tab");
    }

    #[test]
    fn test_icon_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "Tab", None);
        let l = &tc.layouts[0];
        let icon_h = l.icon_rect.bottom - l.icon_rect.top;
        assert_eq!(icon_h, TAB_ICON_SIZE);
        // 縦中央揃え: top と bottom が tab_rect 内で対称
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_ICON_SIZE) / 2;
        assert_eq!(l.icon_rect.top, expected_top);
    }

    #[test]
    fn test_close_btn_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "Tab", None);
        let l = &tc.layouts[0];
        let btn_h = l.close_btn_rect.bottom - l.close_btn_rect.top;
        assert_eq!(btn_h, TAB_CLOSE_BUTTON_SIZE);
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_CLOSE_BUTTON_SIZE) / 2;
        assert_eq!(l.close_btn_rect.top, expected_top);
    }

    #[test]
    fn test_insert_before_selected_shifts_index() {
        let mut tc = make_tab_control();
        tc.insert_tab_mut(0, "A", None);
        tc.set_current_sel_mut(0);

        // 選択中タブ(0) の前に挿入 → selected が 1 にずれる
        tc.insert_tab_mut(0, "B", None);
        assert_eq!(tc.selected_index, Some(1));
    }
}
