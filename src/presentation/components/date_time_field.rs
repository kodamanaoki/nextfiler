//! 日時入力欄（#996）。
//!
//! `SysDateTimePick32` の置き換え。OS の DTP はダークテーマを一切持たず
//! （`DarkMode_*` のテーマクラスが無い・`WM_CTLCOLOR*` を親へ送らない・`NM_CUSTOMDRAW`
//! 非対応）、#903 の共通経路では暗くできなかった。かといって DTP をサブクラスして
//! `WM_PAINT` だけ奪うと、選択中フィールドを知る公開 API が無いためハイライトが失われる。
//!
//! そこで値・書式・選択フィールドを自前で持ち、`dialog_theme` の配色で描く子ウィンドウを
//! 用意した。フィールド送り（←→）・増減（↑↓・ホイール・スピンボタン）・数字入力・
//! クリック選択という DTP の操作は保ったまま、明暗（将来は #905 のハイコントラストも）へ
//! 追随できる。
//!
//! 状態は `tab_control` / `breadcrumb_bar` と同じく `GWLP_USERDATA` に置いた
//! `Box<FieldState>` の生ポインタで参照する。ただし所有は向こうと異なり、`Box::into_raw` で
//! ウィンドウへ手放し、`WM_NCDESTROY` で解放してポインタを消す（向こうはラッパー構造体が
//! `Box` を持ち続け、`Drop` でポインタを外すだけ）。破棄後のメッセージで解放済みメモリを
//! 触らないため、解放より先にポインタを消す点は共通（#997 と同じ理由）。

use crate::presentation::components::specs::DateTimeFieldOperation;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, IDC_IBEAM, LoadCursorW, RegisterClassExW, SWP_NOZORDER, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_CHAR, WM_ENABLE,
    WM_ERASEBKGND, WM_GETDLGCODE, WM_GETFONT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETFOCUS, WM_SETFONT, WNDCLASSEXW,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

mod model;
mod renderer;
mod state;

use model::DateTimeParts;
use state::FieldState;

/// 既定の書式。`set_format` が来るまでこれで描く。
const DEFAULT_FORMAT: &str = "yyyy-MM-dd HH:mm:ss";

const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerDateTimeField");

/// 自前描画の日時入力欄。
pub struct DateTimeField {
    handle: HWND,
}

impl DateTimeField {
    pub fn new(
        parent: HWND,
        id: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_IBEAM)?,
                // 背景は WM_PAINT で塗るためブラシは持たせない。
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視（2 個目以降の生成）

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                None,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                x,
                y,
                width,
                height,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let state = Box::new(FieldState::new(DEFAULT_FORMAT));
            SetWindowLongPtrW(handle, GWLP_USERDATA, Box::into_raw(state) as isize);

            Ok(Self { handle })
        }
    }

    /// 状態へ触る。ウィンドウ破棄後は `None`。
    fn with_state<R>(&self, f: impl FnOnce(&mut FieldState) -> R) -> Option<R> {
        unsafe {
            let ptr = GetWindowLongPtrW(self.handle, GWLP_USERDATA) as *mut FieldState;
            if ptr.is_null() {
                return None;
            }
            Some(f(&mut *ptr))
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut FieldState;
            if ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            if message == WM_NCDESTROY {
                // 生ポインタを先に外してから解放する。以後のメッセージは素通しになる。
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &mut *ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                // ←→↑↓ と数字はこのコントロールが使う。TAB / ENTER / ESC は
                // ダイアログマネージャへ残す（DLGC_WANTALLKEYS は返さない）。
                WM_GETDLGCODE => LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize),
                WM_SETFOCUS => {
                    state.focused = true;
                    state.editor.reset_typing();
                    redraw(window);
                    LRESULT(0)
                }
                WM_KILLFOCUS => {
                    state.focused = false;
                    state.editor.reset_typing();
                    state.wheel.reset();
                    redraw(window);
                    LRESULT(0)
                }
                WM_ENABLE => {
                    state.enabled = wparam.0 != 0;
                    redraw(window);
                    LRESULT(0)
                }
                WM_SETFONT => {
                    state.font = HFONT(wparam.0 as *mut _);
                    if lparam.0 != 0 {
                        redraw(window);
                    }
                    LRESULT(0)
                }
                WM_GETFONT => LRESULT(state.font.0 as isize),
                WM_KEYDOWN => on_key_down(window, state, wparam),
                WM_CHAR => on_char(window, state, wparam),
                WM_LBUTTONDOWN => on_lbutton_down(window, state, lparam),
                WM_LBUTTONUP => on_lbutton_up(window, state),
                // キャプチャを他所へ奪われると WM_LBUTTONUP は来ない。押下表示のまま
                // 固まらないよう、ここでも解除する。
                WM_CAPTURECHANGED => {
                    if state.spin_pressed.take().is_some() {
                        redraw(window);
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => on_mouse_wheel(window, state, wparam),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}

fn redraw(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

fn on_key_down(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let key = wparam.0 as u16;
    let changed = match key {
        k if k == VK_LEFT.0 => state.editor.move_selection(-1),
        k if k == VK_RIGHT.0 => state.editor.move_selection(1),
        k if k == VK_UP.0 => state.editor.step(1),
        k if k == VK_DOWN.0 => state.editor.step(-1),
        k if k == VK_HOME.0 => state.editor.jump_to_bound(false),
        k if k == VK_END.0 => state.editor.jump_to_bound(true),
        _ => return LRESULT(0),
    };
    if changed {
        redraw(window);
    }
    LRESULT(0)
}

fn on_char(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let c = wparam.0 as u32;
    if let Some(digit) = char::from_u32(c).and_then(|c| c.to_digit(10))
        && state.editor.type_digit(digit as u8)
    {
        redraw(window);
    }
    LRESULT(0)
}

fn on_lbutton_down(window: HWND, state: &mut FieldState, lparam: LPARAM) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
    }
    if !state.enabled {
        return LRESULT(0);
    }
    let (x, y) = point_of(lparam);
    let layout = renderer::compute(window, state);

    if layout.hits_spin(x, y) {
        let middle = (layout.spin.top + layout.spin.bottom) / 2;
        let direction = if y < middle { 1 } else { -1 };
        state.spin_pressed = Some(direction);
        state.editor.step(direction);
        unsafe {
            SetCapture(window);
        }
        redraw(window);
        return LRESULT(0);
    }

    if let Some(index) = layout.segment_at(x, y)
        && state.editor.select_index(index)
    {
        redraw(window);
    }
    LRESULT(0)
}

fn on_lbutton_up(window: HWND, state: &mut FieldState) -> LRESULT {
    if state.spin_pressed.take().is_some() {
        unsafe {
            let _ = ReleaseCapture();
        }
        redraw(window);
    }
    LRESULT(0)
}

fn on_mouse_wheel(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    // delta は ±WHEEL_DELTA とは限らないので、1 段ぶん溜まってから動かす。
    let steps = state.wheel.accumulate(delta);
    if steps != 0 && state.editor.step(steps) {
        redraw(window);
    }
    LRESULT(0)
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

impl DateTimeFieldOperation for DateTimeField {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        redraw(self.handle);
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.handle, None, x, y, width, height, SWP_NOZORDER);
        }
        redraw(self.handle);
    }

    fn set_format(&self, format: &str) {
        self.with_state(|s| s.editor.set_format(format));
        redraw(self.handle);
    }

    fn set_system_time(&self, st: SYSTEMTIME) {
        self.with_state(|s| s.editor.set_parts(DateTimeParts::from_system_time(st)));
        redraw(self.handle);
    }

    fn get_system_time(&self) -> Option<SYSTEMTIME> {
        self.with_state(|s| s.editor.parts().to_system_time())
    }

    fn apply_font(&self, font: HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
