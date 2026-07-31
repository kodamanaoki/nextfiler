use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::dialog_theme;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::SetTextColor;

const WM_DPICHANGED: u32 = 0x02E0;

pub trait DialogHandler: Sized {
    fn on_create(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    fn on_command(&mut self, _window: HWND, _id: i32) -> LRESULT {
        LRESULT(0)
    }
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        DialogHelper::restore_parent_and_close(_window);
        LRESULT(0)
    }
    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }

    /// Returns true if the dialog is modal. If false, the state pointer
    /// in `GWLP_USERDATA` will be re-acquired (`Rc::from_raw`) and dropped
    /// automatically during `WM_DESTROY`, then `GWLP_USERDATA` is cleared to 0
    /// so the following `WM_NCDESTROY` cannot touch the freed state.
    fn is_modal(&self) -> bool {
        true
    }

    fn on_dpi_changed(&mut self, _window: HWND, _new_dpi: u32, _suggested_rect: &RECT) -> LRESULT {
        LRESULT(0)
    }

    /// STATIC コントロール 1 個の文字色を差し替える（#801 の「新しい」「大きい」の強調）。
    ///
    /// `None`（既定）なら共通のテーマ配色で描く。地の色は変えられない——強調は文字色だけの
    /// 話で、面を塗り分け始めるとダークとハイコントラストの両方で組み直しが要るため。
    ///
    /// **配色は引数で受け取る**（実装側で `palette_for` を呼び直さないこと）。渡されるのは
    /// `WM_CTLCOLORSTATIC` を受けた側（ダイアログ本体かコンテナ）の配色で、そこにだけ作成時の
    /// モードが焼き付けられている。素の STATIC にはモードが焼き付いていないため、`ctl` から
    /// 解決すると現在のシステム設定を読み直してしまい、開いたままテーマやハイコントラストを
    /// 切り替えたときに、地と通常文字は作成時のまま強調文字だけが新しい配色へ移って読めない
    /// 組み合わせになる（PR#1149 レビュー指摘）。引数で渡すことでその取り違えを起こせなくする。
    fn ctl_text_color(
        &self,
        _ctl: HWND,
        _palette: &dialog_theme::DialogPalette,
    ) -> Option<windows::Win32::Foundation::COLORREF> {
        None
    }

    /// Returns the top y-coordinate of the button area.
    /// If `Some(y)` is returned, the area below y will be painted with
    /// `COLOR_BTNFACE` background and a separator line will be drawn at y.
    /// If `None` (default), no custom painting is performed.
    fn button_area_top(&self) -> Option<i32> {
        None
    }
}

/// `WM_CTLCOLORSTATIC` に対し、ハンドラが指定した文字色があればそれで応答する（#801）。
///
/// 地は共通経路と同じものを返す（ダークはテーマのブラシ、ライトは `COLOR_WINDOW`）ので、
/// ハンドラ側は文字色だけを決めればよい。指定が無ければ `None` を返して共通経路へ落とす。
///
/// 配色は**ここで 1 度だけ解決してハンドラへ渡す**。解決に使えるのはメッセージを受けた
/// `window`（作成時のモードが焼き付けられている側）だけで、子コントロールの HWND から
/// 解決すると凍結を無視して現在のシステム設定を読んでしまうため（PR#1149 レビュー指摘）。
fn handler_text_color<T: DialogHandler>(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    use windows::Win32::Graphics::Gdi::{
        COLOR_WINDOW, GetSysColorBrush, HDC, SetBkColor, SetBkMode, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if state_ptr.is_null() {
        return None;
    }
    let palette = dialog_theme::palette_for(window);
    let state = unsafe { (*state_ptr).try_borrow() }.ok()?;
    let color = state.ctl_text_color(HWND(lparam.0 as *mut _), &palette)?;
    drop(state);

    let hdc = HDC(wparam.0 as *mut _);
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        SetBkColor(hdc, palette.window_bg);
    }
    Some(LRESULT(if palette.is_dark {
        dialog_theme::window_brush(true).0 as isize
    } else {
        unsafe { GetSysColorBrush(COLOR_WINDOW) }.0 as isize
    }))
}

/// # Safety
///
/// This function is intended to be used as a Win32 window procedure.
/// It assumes that `GWLP_USERDATA` contains a valid pointer to `RefCell<T>`,
/// where `T` implements `DialogHandler`. This pointer must have been
/// correctly initialized during `WM_CREATE`.
pub unsafe extern "system" fn dialog_wnd_proc<T: DialogHandler>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, WM_CLOSE, WM_COMMAND, WM_CREATE,
        WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
    };

    if message == WM_CREATE {
        let state_ptr =
            DialogHelper::store_state_ptr(window, lparam) as *const std::cell::RefCell<T>;
        if let Some(state_ref) = unsafe { state_ptr.as_ref() }
            && let Ok(mut state) = state_ref.try_borrow_mut()
        {
            let res = state.on_create(window);
            // 各ダイアログは on_create でコントロールを作り切るため、ここが全ダイアログ共通の
            // 「子が揃った直後」になる。テーマの配布はこの 1 点で済ませる（#903）。
            if res.0 != -1 {
                drop(state);
                dialog_theme::apply_to_dialog(window);
            }
            return res;
        }
        return LRESULT(-1);
    }

    // WM_CTLCOLOR*: ダークテーマでは暗色ブラシを返す（#903）。
    // ライトテーマでは従来どおり、ラベル等の背景をダイアログ背景色（COLOR_WINDOW）に統一する。
    if matches!(
        message,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) {
        // ダイアログ固有の文字色（#801）はテーマの一律配色より先に見る。ここを後ろに置くと
        // ダークでは `on_ctl_color` が先に答えてしまい、強調が効くのがライトだけになる。
        if message == WM_CTLCOLORSTATIC
            && let Some(res) = handler_text_color::<T>(window, wparam, lparam)
        {
            return res;
        }
        if let Some(res) = dialog_theme::on_ctl_color(window, message, wparam, lparam) {
            return res;
        }
        if message == WM_CTLCOLORSTATIC {
            use windows::Win32::Graphics::Gdi::{
                COLOR_WINDOW, GetSysColorBrush, HDC, SetBkMode, TRANSPARENT,
            };
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                let _ = SetBkMode(hdc, TRANSPARENT);
                return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
            }
        }
    }

    // WM_ERASEBKGND: ウィンドウクラスの hbrBackground は COLOR_WINDOW 固定なので、
    // ダークテーマでは地を自前で塗る（#903）。ライトは従来どおりクラスのブラシに任せる。
    if message == windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND {
        let palette = dialog_theme::palette_for(window);
        if palette.is_dark {
            use windows::Win32::Foundation::RECT;
            use windows::Win32::Graphics::Gdi::{FillRect, HDC};
            use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
            let hdc = HDC(wparam.0 as *mut _);
            let mut rect = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut rect);
                let _ = FillRect(hdc, &rect, dialog_theme::window_brush(true));
            }
            return LRESULT(1);
        }
    }

    // 焼き付けたテーマ（`apply_to_dialog`）をウィンドウと一緒に片付ける。
    if message == windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY {
        dialog_theme::release(window);
    }

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if !state_ptr.is_null()
        && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
    {
        if let Some(res) = state.on_message(window, message, wparam, lparam) {
            return res;
        }

        if message == WM_DPICHANGED {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            return state.on_dpi_changed(window, new_dpi, suggested);
        }

        match message {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                return state.on_command(window, id);
            }
            WM_CLOSE => {
                return state.on_close(window);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                if let Some(area_top) = state.button_area_top() {
                    use windows::Win32::Foundation::RECT;
                    use windows::Win32::Graphics::Gdi::{
                        BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
                        LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, SelectObject,
                    };
                    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
                    // ボタン帯もテーマ配色に従う（#903）。ライトのパレットは従来と同じ
                    // COLOR_BTNFACE / COLOR_BTNSHADOW なので、ライト時の見た目は変わらない。
                    let palette = dialog_theme::palette_for(window);
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = unsafe { BeginPaint(window, &mut ps) };
                    let mut client_rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut client_rect);
                    }

                    // ボタンエリアを塗りつぶす
                    let button_rect = RECT {
                        left: client_rect.left,
                        top: area_top,
                        right: client_rect.right,
                        bottom: client_rect.bottom,
                    };
                    unsafe {
                        let brush = CreateSolidBrush(palette.button_area_bg);
                        let _ = FillRect(hdc, &button_rect, brush);
                        let _ = DeleteObject(brush.into());
                    }

                    // 区切り線を描画する
                    let pen = unsafe { CreatePen(PS_SOLID, 1, palette.separator) };
                    let old_pen = unsafe { SelectObject(hdc, pen.into()) };
                    unsafe {
                        let _ = MoveToEx(hdc, client_rect.left, area_top, None);
                        let _ = LineTo(hdc, client_rect.right, area_top);
                        SelectObject(hdc, old_pen);
                        let _ = DeleteObject(pen.into());
                    }

                    unsafe {
                        let _ = EndPaint(window, &ps);
                    };
                    return LRESULT(0);
                }
            }
            WM_DESTROY => {
                let res = state.on_destroy(window);
                let is_modal = state.is_modal();
                drop(state);
                // 所有権の扱いがモーダル／非モーダルで分かれる:
                // - モーダル: 呼び出し側（run_modal_loop の外）が `Rc` を保持し続けるので、
                //   ここでは解放しない。GWLP_USERDATA はそのまま生きたポインタを指す。
                // - 非モーダル: このウィンドウが唯一の所有者なので、ここで `Rc::from_raw` して解放する。
                //   解放後に GWLP_USERDATA を 0 クリアしないと、Win32 が続けて送る WM_NCDESTROY が
                //   解放済みポインタを読んで try_borrow_mut() を呼ぶ UAF になる（null チェックは
                //   ポインタ値が残っているため通過してしまう）。
                if !is_modal {
                    unsafe {
                        let _ = Rc::from_raw(state_ptr as *mut std::cell::RefCell<T>);
                    }
                    DialogHelper::clear_state_ptr(window);
                }
                return res;
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
