use super::state::{TabDrag, TabState};
use super::{drag, new_tab_button};
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_ID, GetParent, GetSystemMetrics, GetWindowLongPtrW, SM_CXDRAG, SM_CYDRAG,
};

/// WM_MOUSEMOVE ハンドラ。ホバー状態を更新し、必要に応じて再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut TabState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);

        // ドラッグ並べ替え（#901）が進行中／始まるなら、ホバーは更新せずそちらを進める。
        if update_drag(state, window, pt, wparam) {
            return LRESULT(0);
        }

        // 新規タブ(+)ボタン（#679）はタブへ重なりうる（帯を超えた分のクランプ）ので先に見る。
        let on_new_tab = hits_new_tab_button(state, pt);

        // ホバー中タブを特定
        let new_tab = if on_new_tab {
            None
        } else {
            state
                .layouts
                .iter()
                .position(|l| PtInRect(&l.tab_rect, pt).as_bool())
        };

        // ×ボタン上にカーソルがあるか確認
        let new_close =
            new_tab.filter(|&i| PtInRect(&state.layouts[i].close_btn_rect, pt).as_bool());

        let changed = state.hovered_tab_index != new_tab
            || state.hovered_close_index != new_close
            || state.hovered_new_tab != on_new_tab;

        if changed {
            state.hovered_tab_index = new_tab;
            state.hovered_close_index = new_close;
            state.hovered_new_tab = on_new_tab;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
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
}

/// ドラッグ並べ替え（#901）をマウス移動に追随させる。処理したら `true`。
///
/// 開始条件は「タブ上で左ボタンを押したまま、`SM_CXDRAG`/`SM_CYDRAG` を超えて動いた」こと。
/// `DragDetect` は使わない — あれは内部で独自のメッセージループを回すため、このバーが持つ
/// マウスキャプチャと描画の流れに割り込んでしまう。
fn update_drag(state: &mut TabState, window: HWND, pt: POINT, wparam: WPARAM) -> bool {
    let Some(pressed) = state.pressed_tab_index else {
        return false;
    };
    // ボタンが離れているのに移動が来た ＝ ドロップの通知を取りこぼしている。掴んだ状態を
    // 持ち越すと、浮いたままのタブが残り、次の押下でそこから続きを掴んだように見える。
    if wparam.0 as u32 & MK_LBUTTON.0 == 0 {
        if state.drag.take().is_some() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
            }
        }
        state.pressed_tab_index = None;
        state.press_origin = None;
        return false;
    }

    match &mut state.drag {
        Some(drag) => drag.dx = pt.x - drag.origin_x,
        None => {
            let Some(origin) = state.press_origin else {
                return false;
            };
            if !exceeds_drag_threshold(origin, pt) {
                return false;
            }
            state.drag = Some(TabDrag {
                index: pressed,
                origin_x: origin.x,
                dx: pt.x - origin.x,
            });
        }
    }
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    true
}

/// `pt` が新規タブ(+)ボタン（#679）の上か。
pub(crate) fn hits_new_tab_button(state: &TabState, pt: POINT) -> bool {
    let rect = new_tab_button::rect_for(&state.layouts, state.client_width, state.dpi);
    unsafe { PtInRect(&rect, pt).as_bool() }
}

/// 押下点からの移動がドラッグ開始と見なせるか。
fn exceeds_drag_threshold(origin: POINT, pt: POINT) -> bool {
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (pt.x - origin.x).abs() > cx || (pt.y - origin.y).abs() > cy
}

/// WM_CAPTURECHANGED ハンドラ。キャプチャを奪われたら**押下ごと**中止する（#901）。順序は変えない。
///
/// ドラッグだけ捨てて押下を残すと中止になっていない: 奪った側が解放してポインタが戻れば
/// 残った開始点から [`update_drag`] がドラッグを再開できるし、そのまま `WM_LBUTTONUP` が
/// 届けば通常のクリック経路に入り、中止したはずのタブを選択／クローズしてしまう。
///
/// 自分から解放したときもこのハンドラは同期で呼ばれるが、[`handle_lbutton_up`] が
/// `ReleaseCapture` の**前に**必要な値をすべて回収するので、そのときここは素通りになる。
pub(crate) fn handle_capture_changed(state: &mut TabState, window: HWND) -> LRESULT {
    let had_drag = state.drag.take().is_some();
    state.pressed_tab_index = None;
    state.press_origin = None;
    // + ボタン（#679）の押下も同じ理由で畳む。残すと、奪われた後に届いた `WM_LBUTTONUP` で
    // 中止したはずの新規タブが開いてしまう。
    state.pressed_new_tab = false;
    if had_drag {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
    }
    LRESULT(0)
}

/// WM_MOUSELEAVE ハンドラ。ホバー状態をクリアして再描画する。
pub(crate) unsafe fn handle_mouse_leave(state: &mut TabState, window: HWND) -> LRESULT {
    unsafe {
        if state.hovered_tab_index.is_some()
            || state.hovered_close_index.is_some()
            || state.hovered_new_tab
        {
            state.hovered_tab_index = None;
            state.hovered_close_index = None;
            state.hovered_new_tab = false;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
        state.tracking_mouse = false;
        LRESULT(0)
    }
}

/// WM_LBUTTONDOWN ハンドラ。押下タブを記録してマウスキャプチャを取得する。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        // キャプチャ取得を先に済ませる。奪い返しは WM_CAPTURECHANGED を同期で呼ぶことがあり、
        // そのハンドラは押下ごと中止するので、あとに置くと今の押下を自分で消してしまう（#901）。
        SetCapture(window);
        // + ボタン（#679）はタブへ重なりうるので先に見る。ボタンの押下ではタブを掴まない
        // （ドラッグ並べ替えの開始点にしない）。
        state.pressed_new_tab = hits_new_tab_button(state, pt);
        state.pressed_tab_index = if state.pressed_new_tab {
            None
        } else {
            state
                .layouts
                .iter()
                .position(|l| PtInRect(&l.tab_rect, pt).as_bool())
        };
        // ドラッグ開始のしきい値はこの点からの距離で測る（#901）。
        state.press_origin = state.pressed_tab_index.map(|_| pt);
        state.drag = None;
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラ。タブ選択または閉じる操作を確定する。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        // 押下・ドラッグの状態は `ReleaseCapture` より**先に**回収する。解放は
        // WM_CAPTURECHANGED を同期で呼び、そのハンドラは（奪われた場合と区別が付かないので）
        // 押下ごと中止として捨てるため（#901）。
        let dragged = state.drag.take();
        let pressed = state.pressed_tab_index.take();
        let pressed_new_tab = std::mem::take(&mut state.pressed_new_tab);
        state.press_origin = None;
        let _ = ReleaseCapture();
        let pt = lparam_to_point(lparam);

        // 新規タブ(+)ボタン（#679）。押したボタンの上で離したときだけ発火させる。
        if pressed_new_tab {
            if hits_new_tab_button(state, pt) {
                let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                send_to_parent(
                    window,
                    AppMessage::NewTab {
                        pane_index: ctrl_id_to_pane_idx(ctrl_id),
                    },
                );
            }
            return LRESULT(0);
        }

        if let Some(drag) = dragged {
            if let Some(message) = finish_drag(state, window, drag) {
                // 借用を手放してから送る（親はこの通知の中でこのバーの並びを書き換える）。
                send_to_parent(window, message);
            }
            return LRESULT(0);
        }

        let released_on = state
            .layouts
            .iter()
            .position(|l| PtInRect(&l.tab_rect, pt).as_bool());

        if let (Some(pressed), Some(released)) = (pressed, released_on)
            && pressed == released
        {
            if PtInRect(&state.layouts[pressed].close_btn_rect, pt).as_bool() {
                // ×ボタンクリック → 親に閉じるメッセージを送信
                if let Ok(parent) = GetParent(window) {
                    let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                    let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
                    send_app_message(
                        parent,
                        AppMessage::CloseTab {
                            pane_index: pane_idx,
                            tab_index: pressed,
                        },
                    );
                }
            } else {
                // タブ選択
                let message = select_tab(state, window, pressed);
                send_to_parent(window, message);
            }
        }
        LRESULT(0)
    }
}

/// ドラッグ並べ替えを確定し、親へ送るべき通知を返す。位置が変わらなければ `None`。
///
/// バーは並べ替えを**自分では行わず**、落とし先だけを親へ渡す。順序の実体は
/// [`Pane::tabs`](crate::presentation::components::pane::Pane::tabs) 側にあり、親がモデルと
/// このバーの両方を [`move_tab`](crate::presentation::components::specs::TabControlOperation::move_tab)
/// で一度に入れ替える。ここで items を触ると同じ入替が二重に掛かる（選択と違って冪等でない）。
///
/// [`select_tab`] と同じく送出とは分けてある — 親はこの通知の中でこのバーを読み書きするため。
fn finish_drag(state: &mut TabState, window: HWND, drag: TabDrag) -> Option<AppMessage> {
    let target = drag::drop_index(&state.layouts, drag.index, drag.dx);
    // ドロップ先に関わらず、掴んだタブの平行移動は消す。
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }

    if target == drag.index {
        return None;
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    Some(AppMessage::TabReordered {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        from_index: drag.index,
        to_index: target,
    })
}

/// WM_MBUTTONUP ハンドラ。中ボタンでタブを閉じる。
/// 中クリックで閉じる対象のタブ。閉じるものが無ければ `None`。
///
/// 「+」ボタン（#679）の上は `None`。タブ列が帯を超えるとボタンは末尾タブへ重なるので、ここで
/// タブを探すと**見えていないタブ**が中クリックで閉じてしまう。ポインタの判定は押下・ホバーと
/// 同じく「+」を優先する。
pub(crate) fn close_target(state: &TabState, pt: POINT) -> Option<usize> {
    if hits_new_tab_button(state, pt) {
        return None;
    }
    state
        .layouts
        .iter()
        .position(|l| unsafe { PtInRect(&l.tab_rect, pt).as_bool() })
}

pub(crate) unsafe fn handle_mbutton_up(state: &TabState, window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        let tab_idx = close_target(state, pt);
        if let Some(idx) = tab_idx
            && let Ok(parent) = GetParent(window)
        {
            let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
            let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
            send_app_message(
                parent,
                AppMessage::CloseTab {
                    pane_index: pane_idx,
                    tab_index: idx,
                },
            );
        }
        LRESULT(0)
    }
}

/// `index` のタブを選び、親へ送るべき通知を返す。
///
/// **送出（[`send_to_parent`]）と分けている**のは、通知が親へ同期送信され、親はその中で
/// このバーを読み返す（タブ内容の差し替え）ため。状態の借用を落としてから送れるようにしてある。
/// 支援技術からの切り替え（[`accessible`](super::accessible)）はこの分割を使う。
pub(crate) fn select_tab(state: &mut TabState, window: HWND, index: usize) -> AppMessage {
    state.selected_index = Some(index);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    AppMessage::TabSelected {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        tab_index: index,
    }
}

/// 親へ通知を送る。親が居なければ何もしない。
pub(crate) fn send_to_parent(window: HWND, message: AppMessage) {
    if let Ok(parent) = unsafe { GetParent(window) } {
        send_app_message(parent, message);
    }
}

pub(crate) fn ctrl_id_to_pane_idx(ctrl_id: i32) -> usize {
    if ctrl_id == crate::presentation::constants::id::TAB_CONTROL_1 {
        0
    } else {
        1
    }
}

pub(crate) fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}
