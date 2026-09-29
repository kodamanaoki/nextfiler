use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::dialog_theme;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::SetTextColor;

const WM_DPICHANGED: u32 = 0x02E0;

thread_local! {
    /// 状態の借用中に届いた `WM_CLOSE` の保留（窓ハンドル単位、#2335）。
    ///
    /// 借用に失敗した `WM_CLOSE` を `DefWindowProcW` へ落とすと、既定処理の `DestroyWindow` で
    /// `on_close` の判断（進捗ダイアログの「× では壊さない」#2037 など）を迂回して窓が壊れる。
    /// そこで印だけ立て、借用を持っているフレームが末尾で `on_close` に判断させる。
    /// 自分への再投函にしないのは、入れ子のループ（`MessageBoxW` など）が即座に取り出して
    /// 借用失敗→再投函を繰り返し、ループの間じゅう空回りするため。
    static PENDING_CLOSE: std::cell::RefCell<std::collections::HashSet<isize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

fn set_pending_close(window: HWND) {
    PENDING_CLOSE.with(|p| p.borrow_mut().insert(window.0 as isize));
}

/// 保留を取り下げ、立っていたかを返す。
fn take_pending_close(window: HWND) -> bool {
    PENDING_CLOSE.with(|p| p.borrow_mut().remove(&(window.0 as isize)))
}

/// 借用中に届いて保留された `WM_CLOSE` を、借用を持っているフレームが戻る直前に処理する
/// （#2335）。
///
/// 通常の `WM_CLOSE` と同じく `on_message` を先に通し、`None` なら `on_close` へ回す——
/// `on_close` だけを呼ぶと、`on_message` で `WM_CLOSE` を拾うダイアログの判断が保留の経路でだけ
/// 迂回される。処理の中（入れ子のループ）で再び届くこともあるので、空になるまで回す。
/// 窓が壊れていれば `WM_NCDESTROY` で保留は取り下げ済みなので、壊れた窓へは呼ばない。
fn drain_pending_close<T: DialogHandler>(state: &mut T, window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, WM_CLOSE};
    while unsafe { IsWindow(Some(window)) }.as_bool() && take_pending_close(window) {
        if state
            .on_message(window, WM_CLOSE, WPARAM(0), LPARAM(0))
            .is_none()
        {
            state.on_close(window);
        }
    }
}

/// `WM_COMMAND` の `wParam` を (コントロール id, 通知コード) へ割る。
///
/// メニュー/アクセラレーターからの `WM_COMMAND` では通知コードがそれぞれ 0 / 1 になり、
/// ボタンの `BN_CLICKED` も 0 なので、**id だけで分岐している腕は通知コードを見なくても
/// 従来どおり動く**。見なければならないのは、同じ id で複数の通知が飛ぶコントロール
/// （LISTBOX・COMBOBOX・EDIT）を拾っている腕だけ。
pub fn command_parts(wparam: WPARAM) -> (i32, u32) {
    let id = (wparam.0 & 0xFFFF) as i32;
    let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
    (id, code)
}

pub trait DialogHandler: Sized {
    fn on_create(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    /// `WM_COMMAND` を処理する。
    ///
    /// `code` は通知コード（`wParam` の HIWORD）。**一覧・コンボ・入力欄の id を拾う腕は
    /// 必ずこれで絞ること**——絞らないと、`LBN_SETFOCUS` / `LBN_KILLFOCUS` / `LBN_DBLCLK`
    /// のようにコントロールが選択変更以外の理由で送ってくる通知でも同じ腕が走る。
    /// 一覧のフォーカスが出入りしただけで編集中の値が選択行の値へ戻る、という形で壊れる
    /// （#1946）。ボタンとメニューしか拾わない腕は `_code` で無視してよい。
    fn on_command(&mut self, _window: HWND, _id: i32, _code: u32) -> LRESULT {
        LRESULT(0)
    }
    /// `WM_CLOSE`（× / Alt+F4）を処理する。既定は窓を閉じる。
    ///
    /// 他のハンドラーが状態を借用している最中（入れ子のメッセージループの中など）に届いた
    /// `WM_CLOSE` は、その場では呼ばれず、借用しているハンドラーから戻った直後に呼ばれる。
    /// **1 回の借用の間に何通届いても、まとめて 1 回**になる（その呼び出しの中で改めて届いた
    /// 分は、もう 1 回）。その時点で窓が既に壊れていれば呼ばれない。`on_message` が
    /// `WM_CLOSE` に `Some` を返すなら、保留の分もそちらが受ける（#2335）。
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        DialogHelper::restore_parent_and_close(_window);
        LRESULT(0)
    }
    /// 窓が壊れたときに 1 回だけ呼ばれる。どの閉じ方（OK / Enter / Esc / × / 外からの
    /// `DestroyWindow`）でも届くので、窓と寿命を共にする資源の後始末はここへ書いてよい。
    ///
    /// **`window` は既に壊れていることがある。** 状態を借用しているハンドラー（`on_command` /
    /// `on_close` / `on_message` / `on_dpi_changed`）の中から
    /// [`DialogHelper::restore_parent_and_close`] などで閉じると、同期で届く `WM_DESTROY` は状態を
    /// 借用できないため、`dialog_wnd_proc` がその借用を返す直前に代わりに呼ぶ。そのときは
    /// 子コントロールも窓も破棄済みで、`GetDlgItem` や `KillTimer` は失敗する（どちらも
    /// 破棄と一緒に片付いているので、失敗して構わない書き方にすること）。
    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    /// 個別の処理を持たないメッセージを受ける。`Some` を返せば既定の処理より優先される。
    ///
    /// **`WM_DESTROY` / `WM_NCDESTROY` は届かない。** 窓の後始末は [`Self::on_destroy`] へ
    /// 書くこと。ここへ渡していた頃は、`WM_DESTROY` に `Some` を返すと `on_destroy` と
    /// 非モーダルの状態回収が丸ごと飛ばされる形になっていた（#2334）。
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
    /// When the window is destroyed from inside a handler that holds the state
    /// borrow (`on_command` / `on_close` / ...), the same reclaim happens instead
    /// at the end of that handler's frame (`finish_destroy`), after `WM_NCDESTROY`.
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

/// `WM_CTLCOLORSTATIC` に対し、ハンドラーが指定した文字色があればそれで応答する（#801）。
///
/// 地は共通経路と同じものを返す（ダークはテーマのブラシ、ライトは `COLOR_WINDOW`）ので、
/// ハンドラー側は文字色だけを決めればよい。指定が無ければ `None` を返して共通経路へ落とす。
///
/// 配色は**ここで 1 度だけ解決してハンドラーへ渡す**。解決に使えるのはメッセージを受けた
/// `window`（作成時のモードが焼き付けられている側）だけで、子コントロールの HWND から
/// 解決すると凍結を無視して現在のシステム設定を読んでしまうため（PR#1149 レビュー指摘）。
fn handler_text_color<T: DialogHandler>(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    use windows::Win32::Graphics::Gdi::{HDC, SetBkColor, SetBkMode, TRANSPARENT};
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
    Some(LRESULT(dialog_theme::static_bg_brush(&palette).0 as isize))
}

/// 窓が壊れたときの後始末（`on_destroy` と非モーダルの状態回収）。
///
/// 呼ぶのは 2 か所——`WM_DESTROY` を借用できたときと、借用を持ったフレームの中で窓が
/// 壊されたとき（[`dialog_wnd_proc`] の末尾）。どちらか一方だけが走る。前者が走れた＝
/// 誰も借用していなかったので、後者の判定をするフレームは存在しない。
fn finish_destroy<T: DialogHandler>(
    mut state: std::cell::RefMut<'_, T>,
    state_ptr: *const std::cell::RefCell<T>,
    window: HWND,
) -> LRESULT {
    let res = state.on_destroy(window);
    let is_modal = state.is_modal();
    drop(state);
    // 所有権の扱いがモーダル／非モーダルで分かれる:
    // - モーダル: 呼び出し側（run_modal_loop の外）が `Rc` を保持し続けるので、
    //   ここでは解放しない。GWLP_USERDATA はそのまま生きたポインタを指す。
    // - 非モーダル: このウィンドウが持つ 1 持ち分を、ここで `Rc::from_raw` して手放す。
    //   多くのダイアログではこれが唯一の持ち分なので、そのまま解放になる。進捗
    //   ダイアログのように呼び出し側も持ち分を持つ場合は割り当てが残るが、**窓が
    //   自分の分を手放すこと自体は変わらない**（#2036）。
    //   解放後に GWLP_USERDATA を 0 クリアしないと、Win32 が続けて送る WM_NCDESTROY が
    //   解放済みポインタを読んで try_borrow_mut() を呼ぶ UAF になる（null チェックは
    //   ポインタ値が残っているため通過してしまう）。窓が既に壊れていればクリアは空振りするが、
    //   そのときは WM_NCDESTROY も済んでいる。
    if !is_modal {
        unsafe {
            let _ = Rc::from_raw(state_ptr as *mut std::cell::RefCell<T>);
        }
        DialogHelper::clear_state_ptr(window);
    }
    res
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
        DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IsWindow, WM_CLOSE, WM_COMMAND,
        WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
        WM_DESTROY, WM_NCDESTROY,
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
                // `on_create` の入れ子のループの中で届いた `WM_CLOSE` の保留（#2335）。作成途中の
                // 窓を `on_close` で壊させず、作成が済んでから通常の `WM_CLOSE` として届くよう
                // 投函し直す（入れ子のループはもう終わっているので、再投函の空回りは起きない）。
                if take_pending_close(window) {
                    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                    let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
            }
            return res;
        }
        return LRESULT(-1);
    }

    // WM_CTLCOLOR*: ダークテーマでは暗色ブラシを返す（#903）。ライトテーマでもラベル等の
    // 背景はダイアログ背景色（COLOR_WINDOW）へ統一する（既定処理は COLOR_BTNFACE で灰色の
    // 帯になる）。明暗の分岐は `dialog_theme::on_ctl_color` が一手に持つ——ここに同じ分岐を
    // 置くと、コンテナ用サブクラス側と 2 か所へ増えて片方だけ直す事故が起きる（#1263）。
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
    // 状態は `WM_DESTROY` で片付け済み（非モーダルなら解放済み）なので、ハンドラーへは渡さない。
    if message == WM_NCDESTROY {
        dialog_theme::release(window);
        // 壊れた窓の保留は判断する相手がいない。残すと、同じハンドル値を再利用した別の窓へ
        // 持ち越される。
        take_pending_close(window);
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }

    // タイトルバーのアプリアイコンを移動先モニターの DPI の大きさへ付け直す（#2193）。
    // 生成時（`register_and_create_window`）の 1 回だけだと、150% → 100% のモニターへ
    // 移したダイアログは 24px を 16px に縮めたぼけた絵のまま残る。状態の借用に依らない
    // ので、`on_dpi_changed` へ渡す前にここで済ませる。
    if message == WM_DPICHANGED {
        let new_dpi = (wparam.0 & 0xFFFF) as u32;
        unsafe { crate::presentation::icon_helper::apply_app_icon(window, new_dpi) };
    }

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if !state_ptr.is_null()
        && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
    {
        // `on_message` より前に受ける。後ろに置くと、`on_message` が `Some` を返しただけで
        // `on_destroy` と非モーダルの状態回収が飛ばされる（#2334）。
        if message == WM_DESTROY {
            return finish_destroy(state, state_ptr, window);
        }

        let res = 'dispatch: {
            if let Some(res) = state.on_message(window, message, wparam, lparam) {
                break 'dispatch Some(res);
            }

            if message == WM_DPICHANGED {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                break 'dispatch Some(state.on_dpi_changed(window, new_dpi, suggested));
            }

            match message {
                WM_COMMAND => {
                    let (id, code) = command_parts(wparam);
                    break 'dispatch Some(state.on_command(window, id, code));
                }
                WM_CLOSE => {
                    break 'dispatch Some(state.on_close(window));
                }
                windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                    if let Some(area_top) = state.button_area_top() {
                        use windows::Win32::Foundation::RECT;
                        use windows::Win32::Graphics::Gdi::{
                            BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint,
                            FillRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, SelectObject,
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
                        break 'dispatch Some(LRESULT(0));
                    }
                }
                _ => {}
            }
            None
        };

        drain_pending_close(&mut *state, window);

        // 借用を持ったまま窓が壊された（`on_command` / `on_close` の中から
        // `restore_parent_and_close` を呼ぶ、いつもの閉じ方）。同期で届いた `WM_DESTROY` は
        // 上の `try_borrow_mut` に失敗して `DefWindowProcW` へ落ちているので、`on_destroy` も
        // 非モーダルの状態回収もまだ誰もしていない。借用を持っているのはこのフレームだけなので、
        // ここで肩代わりする。`WM_NCDESTROY` の処理中は `IsWindow` がまだ真なので、
        // 通常の閉じ方で 2 度走ることはない（`destroying_from_outside_runs_on_destroy_once` が縛る）。
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            finish_destroy(state, state_ptr, window);
            return res.unwrap_or(LRESULT(0));
        }
        if let Some(res) = res {
            return res;
        }
    } else if message == WM_CLOSE && !state_ptr.is_null() {
        // 他のフレームが状態を借用中。`DefWindowProcW` の既定処理は `DestroyWindow` で、
        // `on_close` の判断を迂回して窓を壊すので落とさない。借用しているフレームが戻る
        // ときに `on_close` へ回す（#2335）。
        set_pending_close(window);
        return LRESULT(0);
    }

    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::dialog_helper::WindowCreateParams;
    use std::cell::RefCell;
    use windows::Win32::UI::WindowsAndMessaging::{
        BN_CLICKED, DestroyWindow, LBN_DBLCLK, LBN_KILLFOCUS, LBN_SELCHANGE, LBN_SETFOCUS,
        SendMessageW, WINDOW_EX_STYLE, WM_COMMAND, WS_POPUP,
    };
    use windows::core::w;

    /// 届いた `WM_COMMAND` を (id, 通知コード) のまま記録するだけのハンドラー。
    #[derive(Default)]
    struct RecordingHandler {
        received: Vec<(i32, u32)>,
    }

    impl DialogHandler for RecordingHandler {
        fn on_command(&mut self, _window: HWND, id: i32, code: u32) -> LRESULT {
            self.received.push((id, code));
            LRESULT(0)
        }
    }

    /// `dialog_wnd_proc` に載せた非表示ウィンドウへ `WM_COMMAND` を送り、`on_command` が
    /// 受け取った (id, 通知コード) を返す。
    ///
    /// 実物と同じ [`DialogHelper::register_and_create_window`] で建てる。テスト側で
    /// `CreateWindowExW` を組み直すと、`WM_CREATE` での状態ポインタの受け渡しをテストが
    /// 肩代わりしてしまい、共通経路が壊れていても緑になる（#1667 と同じ形）。
    fn dispatch(commands: &[(i32, u32)]) -> Vec<(i32, u32)> {
        let state = Rc::new(RefCell::new(RecordingHandler::default()));
        let state_ptr = Rc::into_raw(state.clone());

        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerDialogHandlerTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<RecordingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("検証用ウィンドウを作れない");

        for (id, code) in commands {
            let wparam = WPARAM(((*code as usize) << 16) | (*id as u16 as usize));
            unsafe {
                let _ = SendMessageW(window, WM_COMMAND, Some(wparam), None);
            }
        }

        unsafe {
            let _ = DestroyWindow(window);
        }
        // `is_modal` の既定は true なので `WM_DESTROY` は `Rc` を解放しない。ここで戻す。
        let state = unsafe { Rc::from_raw(state_ptr) };
        let received = state.borrow().received.clone();
        drop(state);
        received
    }

    /// **`on_create` が `-1` を返した非モーダルの窓では、`WM_DESTROY` 経路が状態を回収する。**
    ///
    /// Win32 は `WM_CREATE` の `-1` を受けると**窓を破棄してから** `CreateWindowExW` を失敗と
    /// して返す。その破棄で `WM_DESTROY` が走り、[`dialog_wnd_proc`] の非モーダル分岐が
    /// `Rc::from_raw` する——つまり**作成の失敗を見た呼び出し側は、もう所有権を持っていない**。
    /// ここを知らずに呼び出し側が「失敗したのだから自分が戻す」と書くと二重解放になる
    /// （PR#2035 のレビュー指摘。`job_list_dialog::open` が実際にそう書いていた）。
    ///
    /// 観測は `Weak` で行う。強参照が 0 になっても `Weak` は割り当てを生かしたままなので、
    /// **解放後に数を読んでも安全**——生ポインタを覗いて確かめることはできない。
    #[test]
    fn a_failed_on_create_reclaims_the_state_of_a_modeless_dialog() {
        struct FailingHandler;
        impl DialogHandler for FailingHandler {
            fn is_modal(&self) -> bool {
                false
            }
            fn on_create(&mut self, _window: HWND) -> LRESULT {
                LRESULT(-1)
            }
        }

        let state = Rc::new(RefCell::new(FailingHandler));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);

        let result = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerFailingCreateTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<FailingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        });

        assert!(
            result.is_err(),
            "`on_create` が -1 を返したのに `CreateWindowExW` が成功している。\
             この前提が崩れると、下の回収の話もろとも変わる"
        );
        assert_eq!(
            ownership.strong_count(),
            0,
            "非モーダルの `WM_DESTROY` 経路が状態を回収していない。\
             呼び出し側が「作成に失敗＝所有権は自分にある」と考えて `Rc::from_raw` すると\
             二重解放になる"
        );
        // 回収済みなので、ここでは戻さない（戻すと二重解放）。
    }

    /// **モーダルでは逆**——`WM_DESTROY` は回収せず、呼び出し側が持ち続ける。
    ///
    /// 同じ失敗でも所有権の行方が真逆なので、非モーダル側の検査だけだと
    /// 「どちらでも回収される」という誤った読みが通ってしまう。対で置く。
    #[test]
    fn a_failed_on_create_leaves_the_state_to_the_caller_when_modal() {
        struct FailingModalHandler;
        impl DialogHandler for FailingModalHandler {
            fn on_create(&mut self, _window: HWND) -> LRESULT {
                LRESULT(-1)
            }
        }

        let state = Rc::new(RefCell::new(FailingModalHandler));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);

        let result = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerFailingCreateModalTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<FailingModalHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        });

        assert!(result.is_err());
        assert_eq!(
            ownership.strong_count(),
            1,
            "モーダルなのに `WM_DESTROY` が状態を回収している。\
             呼び出し側が持ち続ける前提（`is_modal` の doc）が崩れる"
        );
        // モーダルの規約どおり、呼び出し側であるここが戻す。
        // SAFETY: 強参照が残っている＝この生ポインタの持ち分は誰にも回収されていない。
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        assert_eq!(ownership.strong_count(), 0);
    }

    /// `wParam` を id と通知コードへ割れること。id は `u16` の全域を使うので、0x8000 以上でも
    /// 上位ビットが通知コード側へ漏れない。
    #[test]
    fn command_parts_splits_id_and_notification_code() {
        assert_eq!(command_parts(WPARAM(0x0001_0065)), (0x65, 1));
        assert_eq!(command_parts(WPARAM(0)), (0, 0));
        assert_eq!(command_parts(WPARAM(0xFFFF_8001)), (0x8001, 0xFFFF));
    }

    /// **通知コードが `on_command` まで落ちずに届くこと（#1946）。**
    ///
    /// ここが落ちると、id だけで分岐している一覧の腕が `LBN_SETFOCUS` / `LBN_KILLFOCUS` /
    /// `LBN_DBLCLK` でも走り、一覧からフォーカスが出入りしただけで編集中の値が選択行の値へ
    /// 戻る。**焦点は通知を見分けられるかどうか**なので、「選択変更以外が届かない」ではなく
    /// 「届いた通知が区別できる」ことを測る（絞るのは各ダイアログの腕の側の責務）。
    #[test]
    fn on_command_receives_listbox_notification_code() {
        const ID_LISTBOX: i32 = 101;
        let sent = [
            (ID_LISTBOX, LBN_SELCHANGE),
            (ID_LISTBOX, LBN_SETFOCUS),
            (ID_LISTBOX, LBN_KILLFOCUS),
            (ID_LISTBOX, LBN_DBLCLK),
        ];

        let received = dispatch(&sent);

        assert_eq!(
            received,
            sent.to_vec(),
            "LISTBOX の通知コードが on_command へ届いていない（id だけで分岐すると、フォーカスの出入りでも選択変更と同じ腕が走る）"
        );
    }

    /// ボタンとメニューの従来経路が変わらないこと。`BN_CLICKED` もメニューも通知コードは 0 で、
    /// id だけを見る腕はそのまま動き続ける。
    #[test]
    fn on_command_keeps_button_and_menu_dispatch() {
        const ID_OK: i32 = 1;
        const ID_MENU_ITEM: i32 = 40001;
        let sent = [(ID_OK, BN_CLICKED), (ID_MENU_ITEM, 0)];

        let received = dispatch(&sent);

        assert_eq!(received, sent.to_vec());
    }

    /// `on_command` の中から閉じ（×は既定の `on_close`）、`on_destroy` の回数を数えるハンドラー。
    ///
    /// ダイアログの大半はこの形で閉じ、`on_destroy` にフォント・アイコン・タイマーの後始末を
    /// 持つ。
    struct ClosingHandler {
        destroyed: Rc<std::cell::Cell<u32>>,
        modal: bool,
        /// `on_message` で `WM_DESTROY` / `WM_NCDESTROY` に `Some` を返す（#2334）。
        swallow_destroy: bool,
        /// `on_message` が `WM_DESTROY` / `WM_NCDESTROY` を受けた回数（届かないのが契約）。
        destroy_messages_seen: Rc<std::cell::Cell<u32>>,
    }

    impl DialogHandler for ClosingHandler {
        fn is_modal(&self) -> bool {
            self.modal
        }
        fn on_command(&mut self, window: HWND, _id: i32, _code: u32) -> LRESULT {
            DialogHelper::restore_parent_and_close(window);
            LRESULT(0)
        }
        fn on_destroy(&mut self, _window: HWND) -> LRESULT {
            self.destroyed.set(self.destroyed.get() + 1);
            LRESULT(0)
        }
        fn on_message(
            &mut self,
            _window: HWND,
            message: u32,
            _wparam: WPARAM,
            _lparam: LPARAM,
        ) -> Option<LRESULT> {
            use windows::Win32::UI::WindowsAndMessaging::{WM_DESTROY, WM_NCDESTROY};
            if !matches!(message, WM_DESTROY | WM_NCDESTROY) {
                return None;
            }
            self.destroy_messages_seen
                .set(self.destroy_messages_seen.get() + 1);
            self.swallow_destroy.then_some(LRESULT(0))
        }
    }

    /// 検証用の窓を実物と同じ経路で建て、閉じ方 `close` を当ててから
    /// (`on_destroy` の回数, 閉じた後に窓が生きているか, 状態の強参照の数) を返す。
    ///
    /// モーダルなら呼び出し側の持ち分をここで戻す（戻した後の強参照は 0 になるのが正しいので、
    /// 返す数は戻す**前**に読む）。非モーダルは窓の側が回収しているはずなので戻さない。
    fn close_with(modal: bool, close: impl FnOnce(HWND)) -> (u32, bool, usize) {
        let (destroyed, alive, strong, _) = close_handler_with(modal, false, close);
        (destroyed, alive, strong)
    }

    /// [`close_with`] に、`on_message` が破棄のメッセージを横取りするかを足したもの。
    /// 4 つ目の値は `on_message` が `WM_DESTROY` / `WM_NCDESTROY` を受けた回数。
    fn close_handler_with(
        modal: bool,
        swallow_destroy: bool,
        close: impl FnOnce(HWND),
    ) -> (u32, bool, usize, u32) {
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        let destroyed = Rc::new(std::cell::Cell::new(0));
        let destroy_messages_seen = Rc::new(std::cell::Cell::new(0));
        let state = Rc::new(RefCell::new(ClosingHandler {
            destroyed: destroyed.clone(),
            modal,
            swallow_destroy,
            destroy_messages_seen: destroy_messages_seen.clone(),
        }));
        let ownership = Rc::downgrade(&state);
        let state_ptr = Rc::into_raw(state);
        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerClosingHandlerTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<ClosingHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("検証用ウィンドウを作れない");

        close(window);

        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        let strong = ownership.strong_count();
        if modal {
            // SAFETY: モーダルの規約どおり、呼び出し側であるここの持ち分が残っている
            // （窓が回収していたら `strong == 0` で各テストの表明が落ちる。ここで条件を付けて
            // 戻しを飛ばすと、その退行を覆い隠す）。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
        (destroyed.get(), alive, strong, destroy_messages_seen.get())
    }

    fn send_ok(window: HWND) {
        unsafe {
            let _ = SendMessageW(window, WM_COMMAND, Some(WPARAM(1)), None);
        }
    }

    /// **`on_command` の中から閉じても `on_destroy` が 1 回走ること。**
    ///
    /// `restore_parent_and_close` の `DestroyWindow` が同期で送る `WM_DESTROY` は、`on_command`
    /// を呼んでいるフレームが状態を借用中なので `try_borrow_mut` に失敗して `DefWindowProcW`
    /// へ落ちる。以前はそこで終わりで、OK / Enter / Esc で閉じるたびに `on_destroy` の後始末
    /// （DPI 変更で作り直したフォント、上書き確認のアイコン、ジョブ一覧のタイマー）が漏れていた。
    #[test]
    fn closing_from_on_command_runs_on_destroy_once() {
        let (destroyed, alive, strong) = close_with(true, send_ok);
        assert!(!alive, "前提: on_command の中で窓が壊れている");
        assert_eq!(
            strong, 1,
            "モーダルの持ち分を窓が回収した（show() の Rc::from_raw が二重解放になる）"
        );
        assert_eq!(
            destroyed, 1,
            "on_command の中から閉じたのに on_destroy が 1 回走っていない（0 なら後始末が漏れる、2 なら二重解放）"
        );
    }

    /// 既定の `on_close`（× / Alt+F4）も同じ形で閉じる。
    #[test]
    fn closing_from_default_on_close_runs_on_destroy_once() {
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        let (destroyed, alive, strong) = close_with(true, |window| unsafe {
            let _ = SendMessageW(window, WM_CLOSE, None, None);
        });
        assert!(!alive);
        assert_eq!(
            destroyed, 1,
            "既定の on_close で閉じたのに on_destroy が 1 回走っていない"
        );
        assert_eq!(strong, 1, "モーダルの持ち分を窓が回収した");
    }

    /// 借用の外から壊す従来の経路は `WM_DESTROY` の受け口が受ける。肩代わりの経路と重ならず、
    /// 1 回のままであること。
    #[test]
    fn destroying_from_outside_runs_on_destroy_once() {
        let (destroyed, alive, strong) = close_with(true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(strong, 1, "モーダルの持ち分を窓が回収した");
    }

    /// **非モーダルを `on_command` の中から閉じると、窓の持ち分が回収されること。**
    ///
    /// 回収は `WM_DESTROY` の受け口の仕事なので、`on_destroy` と一緒に取りこぼしていた——
    /// ジョブ一覧を閉じるボタンで閉じるたびに状態がまるごと漏れていた。
    #[test]
    fn closing_a_modeless_dialog_from_on_command_reclaims_its_state() {
        let (destroyed, alive, strong) = close_with(false, send_ok);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(
            strong, 0,
            "非モーダルの窓が自分の持ち分を手放していない（窓はもう無いので、誰も回収できない）"
        );
    }

    fn destroy_from_outside(window: HWND) {
        unsafe {
            let _ = DestroyWindow(window);
        }
    }

    /// **`on_message` が `WM_DESTROY` に `Some` を返しても、`on_destroy` が 1 回走ること。**
    ///
    /// 以前は `on_message` を先に呼び、`Some` ならそこで戻っていたので、`WM_DESTROY` の後始末
    /// （`finish_destroy`）へ届かなかった（#2334）。
    #[test]
    fn swallowing_wm_destroy_in_on_message_still_runs_on_destroy() {
        let (destroyed, alive, strong, _) = close_handler_with(true, true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(
            destroyed, 1,
            "on_message が WM_DESTROY を横取りすると on_destroy が走らない"
        );
        assert_eq!(strong, 1, "モーダルの持ち分を窓が回収した");
    }

    /// 非モーダルでは、同じ横取りで窓の持ち分の回収まで飛ばされていた（状態がまるごと漏れる）。
    #[test]
    fn swallowing_wm_destroy_in_on_message_still_reclaims_a_modeless_dialog() {
        let (destroyed, alive, strong, _) = close_handler_with(false, true, destroy_from_outside);
        assert!(!alive);
        assert_eq!(destroyed, 1);
        assert_eq!(
            strong, 0,
            "on_message が WM_DESTROY を横取りすると非モーダルの窓が持ち分を手放さない"
        );
    }

    /// **`on_message` へは `WM_DESTROY` も `WM_NCDESTROY` も届かないこと**（doc の契約）。
    ///
    /// 状態が `WM_NCDESTROY` まで生きているのはモーダルだけ（非モーダルは `WM_DESTROY` で
    /// `GWLP_USERDATA` を 0 にする）なので、モーダルで測る。`WM_NCDESTROY` が渡ると、
    /// `Some` を返しただけで既定処理（`DefWindowProcW`）が飛ばされる。
    #[test]
    fn on_message_receives_neither_destroy_message() {
        let (destroyed, _, _, seen) = close_handler_with(true, true, destroy_from_outside);
        assert_eq!(destroyed, 1);
        assert_eq!(
            seen, 0,
            "on_message へ WM_DESTROY / WM_NCDESTROY が渡っている"
        );
    }

    /// 状態を借用中のハンドラーの中で自分へ `WM_CLOSE` を受け、`on_close` の回数を数える
    /// ハンドラー（#2335）。入れ子のループの中で `WM_CLOSE` が届く形を、同期の送信で作る。
    struct CloseWhileBorrowedHandler {
        opts: CloseWhileBorrowedOpts,
        close_calls: Rc<std::cell::Cell<u32>>,
        /// `on_message` が `WM_CLOSE` を受けた回数。
        close_messages_seen: Rc<std::cell::Cell<u32>>,
        destroyed: Rc<std::cell::Cell<u32>>,
        /// `on_command` の中で `WM_CLOSE` を受けた直後に、窓がまだ生きていたか。
        alive_after_close: Rc<std::cell::Cell<bool>>,
    }

    #[derive(Clone, Copy, Default)]
    struct CloseWhileBorrowedOpts {
        /// `on_close` で窓を壊さない（進捗ダイアログの × と同じ判断、#2037）。
        keep_open_on_close: bool,
        /// `WM_CLOSE` を受けた後、`on_command` 自身が窓を閉じる。
        close_in_command: bool,
        /// `on_command` の中で送る `WM_CLOSE` の通数（0 は 1 通として扱う）。
        sends_in_command: u32,
        /// 1 回目の `on_close` の中で、もう 1 通 `WM_CLOSE` を受ける。
        resend_in_first_on_close: bool,
        /// `on_message` が `WM_CLOSE` に `Some` を返して横取りする。
        intercept_in_on_message: bool,
        /// `on_command` でなく `on_create` の中で `WM_CLOSE` を受ける。
        send_in_create: bool,
    }

    fn send_close(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
        unsafe {
            let _ = SendMessageW(window, WM_CLOSE, None, None);
        }
    }

    impl DialogHandler for CloseWhileBorrowedHandler {
        fn on_create(&mut self, window: HWND) -> LRESULT {
            if self.opts.send_in_create {
                send_close(window);
            }
            LRESULT(0)
        }
        fn on_command(&mut self, window: HWND, _id: i32, _code: u32) -> LRESULT {
            use windows::Win32::UI::WindowsAndMessaging::IsWindow;
            for _ in 0..self.opts.sends_in_command.max(1) {
                send_close(window);
            }
            // 修正前はここで窓が壊れており、戻ったハンドラーは存在しない窓に対して続きを
            // 処理していた。表明はテスト本体で行う（窓プロシージャ越しの panic は abort になる）。
            self.alive_after_close
                .set(unsafe { IsWindow(Some(window)) }.as_bool());
            if self.opts.close_in_command {
                DialogHelper::restore_parent_and_close(window);
            }
            LRESULT(0)
        }
        fn on_close(&mut self, window: HWND) -> LRESULT {
            self.close_calls.set(self.close_calls.get() + 1);
            if self.opts.resend_in_first_on_close && self.close_calls.get() == 1 {
                send_close(window);
            }
            if !self.opts.keep_open_on_close {
                DialogHelper::restore_parent_and_close(window);
            }
            LRESULT(0)
        }
        fn on_destroy(&mut self, _window: HWND) -> LRESULT {
            self.destroyed.set(self.destroyed.get() + 1);
            LRESULT(0)
        }
        fn on_message(
            &mut self,
            _window: HWND,
            message: u32,
            _wparam: WPARAM,
            _lparam: LPARAM,
        ) -> Option<LRESULT> {
            use windows::Win32::UI::WindowsAndMessaging::WM_CLOSE;
            if message != WM_CLOSE {
                return None;
            }
            self.close_messages_seen
                .set(self.close_messages_seen.get() + 1);
            self.opts.intercept_in_on_message.then_some(LRESULT(0))
        }
    }

    /// [`close_while_borrowed`] の観測値。
    struct CloseWhileBorrowed {
        close_calls: u32,
        close_messages_seen: u32,
        destroyed: u32,
        /// `on_command` の中で `WM_CLOSE` を受けた直後に窓が生きていたか。
        alive_during_command: bool,
        /// 駆動が済んだ後に窓が生きているか。
        alive: bool,
        /// 保留の印が残っているか。
        pending: bool,
    }

    /// 検証用の窓を建てて駆動し、観測値を返す。`send_in_create` なら作成後にこのスレッドの
    /// キューを汲み尽くし、そうでなければ `on_command` を 1 回送る。窓が生きていれば最後に
    /// 外から壊す。
    fn close_while_borrowed(opts: CloseWhileBorrowedOpts) -> CloseWhileBorrowed {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW,
        };

        let close_calls = Rc::new(std::cell::Cell::new(0));
        let close_messages_seen = Rc::new(std::cell::Cell::new(0));
        let destroyed = Rc::new(std::cell::Cell::new(0));
        let alive_after_close = Rc::new(std::cell::Cell::new(false));
        let state = Rc::new(RefCell::new(CloseWhileBorrowedHandler {
            opts,
            close_calls: close_calls.clone(),
            close_messages_seen: close_messages_seen.clone(),
            destroyed: destroyed.clone(),
            alive_after_close: alive_after_close.clone(),
        }));
        let state_ptr = Rc::into_raw(state);
        let window = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: HWND::default(),
            class_name: w!("NextFilerCloseWhileBorrowedTest"),
            title: "",
            width: 100,
            height: 100,
            style: WS_POPUP,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<CloseWhileBorrowedHandler>,
            state_ptr: state_ptr as *mut _,
            dpi: 96,
        })
        .expect("検証用ウィンドウを作れない");

        if opts.send_in_create {
            // 作成が済んだ時点では、保留の分はまだ `on_close` へ回っていないこと。
            alive_after_close.set(close_calls.get() == 0);
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, Some(window), 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
        } else {
            send_ok(window);
        }

        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        let pending = PENDING_CLOSE.with(|p| p.borrow().contains(&(window.0 as isize)));
        // 片付けの `destroy_from_outside` も `on_destroy` を数えるので、その前に読む。
        let observed = CloseWhileBorrowed {
            close_calls: close_calls.get(),
            close_messages_seen: close_messages_seen.get(),
            destroyed: destroyed.get(),
            alive_during_command: alive_after_close.get(),
            alive,
            pending,
        };
        if alive {
            destroy_from_outside(window);
        }
        // SAFETY: 既定の `is_modal` は true なので、呼び出し側であるここの持ち分が残っている。
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        observed
    }

    /// **借用中に届いた `WM_CLOSE` は、窓を壊さず `on_close` に判断させること（#2335）。**
    ///
    /// 以前は借用に失敗して `DefWindowProcW` へ落ち、既定処理の `DestroyWindow` で窓が
    /// 壊れていた——`on_close` で「× では壊さない」と決めたダイアログでも。
    #[test]
    fn close_while_borrowed_defers_to_on_close() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            ..Default::default()
        });
        assert!(
            r.alive_during_command,
            "借用中に届いた WM_CLOSE で、on_command の最中に窓が壊れた"
        );
        assert!(
            r.alive,
            "on_close は窓を壊さないと決めたのに、借用中の WM_CLOSE で窓が壊れた"
        );
        assert_eq!(
            r.close_calls, 1,
            "借用中に届いた WM_CLOSE が、借用が解けた後に on_close へ回っていない"
        );
        assert_eq!(r.destroyed, 0);
        assert!(!r.pending, "on_close へ回した後も保留が残っている");
    }

    /// 既定どおり窓を閉じる `on_close` なら、借用が解けた時点で閉じ、後始末は 1 回だけ走る。
    #[test]
    fn close_while_borrowed_with_closing_on_close_destroys_once() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts::default());
        assert!(
            r.alive_during_command,
            "借用中に届いた WM_CLOSE で、on_command の最中に窓が壊れた"
        );
        assert!(!r.alive, "on_close が閉じると決めたのに窓が残っている");
        assert_eq!(r.close_calls, 1);
        assert_eq!(
            r.destroyed, 1,
            "保留の on_close で閉じたのに on_destroy が 1 回走っていない"
        );
        assert!(!r.pending);
    }

    /// 借用しているハンドラー自身が窓を閉じたなら、保留は捨てる。壊れた窓へ `on_close` を
    /// 呼ばず、同じハンドル値を再利用した別の窓へ保留を持ち越さない。
    #[test]
    fn pending_close_is_dropped_when_the_borrowing_handler_destroys_the_window() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            close_in_command: true,
            ..Default::default()
        });
        assert!(r.alive_during_command);
        assert!(!r.alive, "前提: on_command の中で窓が壊れている");
        assert_eq!(r.close_calls, 0, "壊れた窓に対して保留の on_close を呼んだ");
        assert_eq!(r.destroyed, 1);
        assert!(
            !r.pending,
            "壊れた窓の保留が残っている（ハンドル値の再利用で持ち越される）"
        );
    }

    /// 1 回の借用の間に何通届いても `on_close` はまとめて 1 回（`on_close` の doc の約束）。
    #[test]
    fn several_closes_during_one_borrow_reach_on_close_once() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            sends_in_command: 3,
            ..Default::default()
        });
        assert!(r.alive);
        assert_eq!(
            r.close_calls, 1,
            "1 回の借用の間に届いた WM_CLOSE が 1 回にまとまっていない"
        );
        assert!(!r.pending);
    }

    /// 保留の `on_close` の中で改めて届いた分は、もう 1 回回す（取りこぼさない）。
    #[test]
    fn a_close_arriving_during_the_deferred_on_close_is_handled_too() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            resend_in_first_on_close: true,
            ..Default::default()
        });
        assert!(r.alive);
        assert_eq!(
            r.close_calls, 2,
            "保留の on_close の最中に届いた WM_CLOSE が取りこぼされた"
        );
        assert!(
            !r.pending,
            "保留の on_close の最中に届いた分の保留が残っている"
        );
    }

    /// **`on_message` が `WM_CLOSE` を横取りするダイアログでは、保留の分もそちらが受けること。**
    ///
    /// 保留の経路で `on_close` だけを呼ぶと、通常の `WM_CLOSE` では効く `on_message` の判断が
    /// 借用中に届いた分だけで迂回される（#2335 と同じ形の迂回）。
    #[test]
    fn a_deferred_close_goes_through_on_message_first() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            intercept_in_on_message: true,
            ..Default::default()
        });
        assert_eq!(
            r.close_messages_seen, 1,
            "保留の WM_CLOSE が on_message を通っていない"
        );
        assert_eq!(
            r.close_calls, 0,
            "on_message が横取りした WM_CLOSE が、保留の経路でだけ on_close へ回った"
        );
        assert!(r.alive);
        assert!(!r.pending);
    }

    /// `on_create` の中で届いた `WM_CLOSE` は、作成途中の窓では `on_close` へ回さず、作成が
    /// 済んでから通常の `WM_CLOSE` として 1 回届くこと（次に借用できた無関係のメッセージの
    /// ついでに回ると、`on_close` が予期しない時点で走る）。
    #[test]
    fn a_close_during_on_create_is_handled_after_creation() {
        let r = close_while_borrowed(CloseWhileBorrowedOpts {
            keep_open_on_close: true,
            send_in_create: true,
            ..Default::default()
        });
        assert!(
            r.alive_during_command,
            "作成の途中（on_create の借用中）で on_close が呼ばれた"
        );
        assert_eq!(
            r.close_calls, 1,
            "on_create の中で届いた WM_CLOSE が、作成後に on_close へ届いていない"
        );
        assert!(r.alive);
        assert!(
            !r.pending,
            "on_create の中で届いた WM_CLOSE の保留が残っている"
        );
    }
}
