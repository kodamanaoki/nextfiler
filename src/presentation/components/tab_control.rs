use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::constants::layout::{
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
    TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
};
use crate::presentation::theme::{TabColors, Theme};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::Graphics::Gdi::{GetDC, GetTextExtentPoint32W, HFONT, ReleaseDC, SelectObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HICON, HMENU, IDC_ARROW, LoadCursorW, RegisterClassExW, SetWindowLongPtrW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_VISIBLE,
};
use windows::core::w;

mod accessible;
pub(crate) mod drag;
mod event_handler;
mod renderer;
mod state;

use state::{TabItem, TabLayout, TabState};

/// ウィンドウクラス名。登録・生成・[`accessible`] のクラス照合の単一の定義元。
const CLASS_NAME: windows::core::PCWSTR = w!("NextfilerTabBar");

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
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                // 生成直後に pane_layout が DPI スケール済みの実サイズを与えるため、
                // ここは画面に出ないプレースホルダー。定数変更が伝播するよう
                // リテラルではなくレイアウト定数を使う。
                TAB_MIN_WIDTH,
                TAB_CONTROL_HEIGHT,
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
                press_origin: None,
                drag: None,
                font: HFONT::default(),
                dpi: 96,
                colors: TabColors::default(),
                tracking_mouse: false,
                last_a11y: Default::default(),
            });

            // 状態への生ポインタを GWLP_USERDATA に格納
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut TabState as isize,
            );

            // 支援技術向けの名前（#802）。個々のタブは自前描画で子ウィンドウを持たないため、
            // タブ単位の公開は後続 Issue。
            crate::presentation::accessibility::set_accessible_name(
                handle,
                &crate::fl!("acc-name-tab-bar"),
            );

            Ok(Self { handle, state })
        }
    }

    /// ウィンドウプロシージャ本体。
    ///
    /// メッセージ処理そのものは [`Self::dispatch`] が行い、ここでは処理後に支援技術への
    /// WinEvent を出す（#1222）。タブは別ペインの操作でも切り替わるため、変化させた側に
    /// 通知を覚えさせず、毎メッセージ後に現在値を導出して前回と比べる。
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // 支援技術からの問い合わせ（#1222）。タブを公開するのは `OBJID_CLIENT` だけで、
            // ウィンドウ枠は既定の標準オブジェクトに任せる。
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut TabState;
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
                // キャプチャを奪われたらドラッグ並べ替えを中止する（#901）。
                WM_CAPTURECHANGED => event_handler::handle_capture_changed(&mut *state_ptr, window),
                WM_MBUTTONUP => event_handler::handle_mbutton_up(&*state_ptr, window, lparam),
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

    /// 押下中／ドラッグ中の index を捨てる（#901）。**並ぶ枚数や順番が変わる操作の前後で必ず呼ぶ。**
    ///
    /// これらは表示順の index なので、タブが増減・移動すると別のタブを指してしまう。
    /// マウスで掴んでいる最中でもキーボードやジョブ完了で並びは変わる（ドラッグ中の
    /// `Ctrl+Insert` など）ため、押したまま並びが変わったら掴み直させる。
    fn forget_press(&mut self) {
        self.state.drag = None;
        self.state.pressed_tab_index = None;
        self.state.press_origin = None;
    }

    fn update_layout(&mut self) {
        self.recompute_layout();
        self.invalidate();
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
        self.forget_press();
        self.update_layout();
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
        self.forget_press();
        self.update_layout();
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        let len = self.state.items.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let item = self.state.items.remove(from);
        self.state.items.insert(to, item);
        self.state.selected_index = self
            .state
            .selected_index
            .map(|sel| drag::follow_index(sel, from, to));
        // 並べ替えでタブの位置が変わるので、押下もホバーも引き直させる。
        self.forget_press();
        self.state.hovered_tab_index = None;
        self.state.hovered_close_index = None;
        self.update_layout();
    }

    fn set_item_text(&mut self, index: usize, text: &str) {
        if let Some(item) = self.state.items.get_mut(index) {
            item.caption = text.to_owned();
            self.update_layout();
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
            self.update_layout();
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
        self.update_layout();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.update_layout();
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        self.state.layouts.iter().position(|l| unsafe {
            windows::Win32::Graphics::Gdi::PtInRect(&l.tab_rect, pt).as_bool()
        })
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
                press_origin: None,
                drag: None,
                font: HFONT::default(),
                dpi: 96,
                colors: TabColors::default(),
                tracking_mouse: false,
                last_a11y: Default::default(),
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

    /// タブ 3 枚（キャプションは A/B/C）のバー。
    fn tab_control_with_abc() -> TabControl {
        let mut tc = make_tab_control();
        for (i, caption) in ["A", "B", "C"].iter().enumerate() {
            tc.insert_tab(i, caption, None);
        }
        tc
    }

    fn captions(tc: &TabControl) -> Vec<&str> {
        tc.state.items.iter().map(|i| i.caption.as_str()).collect()
    }

    /// 並べ替えは items だけでなく配置も作り直す（#901）。
    /// 幅はキャプションで変わるので、動かしたあとのヒットテストが新しい並びを指す。
    #[test]
    fn test_move_tab_reorders_items_and_layout() {
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1); // B

        tc.move_tab(0, 2); // A を末尾へ → [B, C, A]

        assert_eq!(captions(&tc), vec!["B", "C", "A"]);
        assert_eq!(tc.state.layouts.len(), 3);
        // 先頭タブ内の点は B を指す。
        let pt = POINT {
            x: tc.state.layouts[0].tab_rect.right - 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt), Some(0));
        // 配置は左詰めで詰め直されている。
        assert_eq!(tc.state.layouts[0].tab_rect.left, 0);
        assert_eq!(
            tc.state.layouts[1].tab_rect.left,
            tc.state.layouts[0].tab_rect.right
        );
    }

    /// 選択中タブは index ではなく**同一性**で追随する（#901）。
    #[test]
    fn test_move_tab_selection_follows_the_same_tab() {
        // 掴んだタブ自身が選択中なら、選択は移動先へ付いていく。
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(0);
        tc.move_tab(0, 2);
        assert_eq!(tc.state.selected_index, Some(2));

        // 追い越された側が選択中なら、index がずれて同じタブを指し続ける。
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1); // B
        tc.move_tab(2, 0); // C を先頭へ → [C, A, B]
        assert_eq!(captions(&tc), vec!["C", "A", "B"]);
        assert_eq!(tc.state.selected_index, Some(2), "B を指したまま");
    }

    /// 動かない指定では並びも選択も触らない。
    #[test]
    fn test_move_tab_ignores_no_op_and_out_of_range() {
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1);

        tc.move_tab(1, 1);
        tc.move_tab(3, 0);
        tc.move_tab(0, 3);

        assert_eq!(captions(&tc), vec!["A", "B", "C"]);
        assert_eq!(tc.state.selected_index, Some(1));
    }

    /// キャプチャを奪われたら、ドラッグだけでなく**押下ごと**畳む（#901, PR#1245 レビュー指摘）。
    ///
    /// `drag` だけ消して押下を残すと中止になっていない: 奪った側が解放してポインタが戻れば
    /// 残った開始点からドラッグを再開でき、そのまま `WM_LBUTTONUP` が届けば通常のクリック経路に
    /// 入って、中止したはずのタブを選択／クローズしてしまう。
    #[test]
    fn test_capture_loss_cancels_the_whole_press() {
        let mut tc = tab_control_with_abc();
        tc.state.pressed_tab_index = Some(1);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });
        tc.state.drag = Some(state::TabDrag {
            index: 1,
            origin_x: 5,
            dx: 60,
        });

        event_handler::handle_capture_changed(&mut tc.state, HWND(std::ptr::null_mut()));

        assert!(tc.state.drag.is_none(), "ドラッグが残った");
        assert_eq!(
            tc.state.pressed_tab_index, None,
            "押下が残ると WM_LBUTTONUP でクリックが成立してしまう"
        );
        assert!(
            tc.state.press_origin.is_none(),
            "開始点が残るとドラッグを再開できてしまう"
        );
    }

    /// 掴んでいなくても（ドラッグ前の押下だけでも）キャプチャ喪失で押下は消える。
    #[test]
    fn test_capture_loss_cancels_a_press_that_never_became_a_drag() {
        let mut tc = tab_control_with_abc();
        tc.state.pressed_tab_index = Some(0);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });

        event_handler::handle_capture_changed(&mut tc.state, HWND(std::ptr::null_mut()));

        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(tc.state.press_origin.is_none());
    }

    /// タブが増減したら掴んでいた index も捨てる（#901）。
    ///
    /// 掴んだままでもキーボードやジョブ完了で並びは変わる（ドラッグ中の `Ctrl+Insert` など）。
    /// index を持ち越すと、離した時点で**別のタブ**を動かしてしまう。
    #[test]
    fn test_insert_and_delete_forget_an_in_flight_press() {
        for change in ["insert", "delete"] {
            let mut tc = tab_control_with_abc();
            tc.state.pressed_tab_index = Some(2);
            tc.state.press_origin = Some(POINT { x: 5, y: 5 });
            tc.state.drag = Some(state::TabDrag {
                index: 2,
                origin_x: 5,
                dx: 60,
            });

            match change {
                "insert" => tc.insert_tab(0, "D", None),
                _ => tc.delete_tab(0),
            }

            assert!(tc.state.drag.is_none(), "{change} でドラッグが残った");
            assert_eq!(tc.state.pressed_tab_index, None, "{change}");
            assert!(tc.state.press_origin.is_none(), "{change}");
        }
    }

    /// 並べ替えでタブの位置が変わるため、ホバーとドラッグは引き継がない（#901）。
    /// 引き継ぐと、カーソルの下に無いタブが hover 色で描かれたままになる。
    #[test]
    fn test_move_tab_drops_transient_pointer_state() {
        let mut tc = tab_control_with_abc();
        tc.state.hovered_tab_index = Some(0);
        tc.state.hovered_close_index = Some(0);
        tc.state.pressed_tab_index = Some(0);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 200,
        });

        tc.move_tab(0, 2);

        assert_eq!(tc.state.hovered_tab_index, None);
        assert_eq!(tc.state.hovered_close_index, None);
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(tc.state.press_origin.is_none());
        assert!(tc.state.drag.is_none());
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
