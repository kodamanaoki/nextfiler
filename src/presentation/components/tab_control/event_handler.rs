use super::scroll::{self, ScrollDir};
use super::state::{TabDrag, TabState};
use super::{DRAG_SCROLL_TIMER_ID, drag, new_tab_button};
use crate::presentation::constants::layout::TAB_DRAG_SCROLL_INTERVAL_MS;
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_ID, GetParent, GetSystemMetrics, GetWindowLongPtrW, KillTimer, SM_CXDRAG,
    SM_CYDRAG, SetTimer,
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

        // 帯の付属物（+ ボタン #679・横スクロールのシェブロン #1257）が先。タブの当たり判定は
        // これらを避ける（[`tab_at`]）ので、ここも同じ順序で見る。
        let on_new_tab = hits_new_tab_button(state, pt);
        // 端に着いたシェブロンは押しても動かないので、光らせもしない。
        let on_scroll = hits_scroll_button(state, pt)
            .filter(|&dir| scroll::can_scroll(&state.geometry, state.scroll_x, dir));

        // ホバー中タブを特定
        let new_tab = tab_at(state, pt);

        // ×ボタン上にカーソルがあるか確認
        let new_close =
            new_tab.filter(|&i| PtInRect(&state.layouts[i].close_btn_rect, pt).as_bool());

        let changed = state.hovered_tab_index != new_tab
            || state.hovered_close_index != new_close
            || state.hovered_new_tab != on_new_tab
            || state.hovered_scroll != on_scroll;

        if changed {
            state.hovered_tab_index = new_tab;
            state.hovered_close_index = new_close;
            state.hovered_new_tab = on_new_tab;
            state.hovered_scroll = on_scroll;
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
        sync_drag_scroll_timer(state, window);
        return false;
    }

    match &mut state.drag {
        Some(drag) => {
            drag.dx = pt.x + state.scroll_x - drag.origin_x;
            drag.pointer_x = pt.x;
        }
        None => {
            let Some(origin) = state.press_origin else {
                return false;
            };
            if !exceeds_drag_threshold(origin, pt) {
                return false;
            }
            state.drag = Some(TabDrag {
                index: pressed,
                // 開始点も移動量もタブ列座標で持つ（#1257）。差分に送り量が乗るので、
                // 端で帯が動いても掴んだタブはポインタの下に留まる。
                origin_x: origin.x + state.scroll_x,
                dx: pt.x - origin.x,
                pointer_x: pt.x,
            });
        }
    }
    // 窓の外まで運んでいる間は帯を送り続ける（#1257）。
    sync_drag_scroll_timer(state, window);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    true
}

/// ドラッグ中の端送り（#1257）のタイマーを、いまの状況へ合わせる。
///
/// **ドラッグの状態やポインタ位置が変わる経路すべてで呼ぶ。** 張りっぱなしにすると、掴んでいない
/// のに帯が動き続ける。
pub(crate) fn sync_drag_scroll_timer(state: &mut TabState, window: HWND) {
    let want = state.drag.as_ref().is_some_and(|d| {
        scroll::drag_scroll_dir(&state.geometry, d.pointer_x)
            .is_some_and(|dir| scroll::can_scroll(&state.geometry, state.scroll_x, dir))
    });
    if want == state.drag_scroll_timer {
        return;
    }
    // HWND を持たないダミー（単体テスト）は状態だけ持ち、OS のタイマーには触らない。
    if !window.0.is_null() {
        unsafe {
            if want {
                SetTimer(
                    Some(window),
                    DRAG_SCROLL_TIMER_ID,
                    TAB_DRAG_SCROLL_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(window), DRAG_SCROLL_TIMER_ID);
            }
        }
    }
    state.drag_scroll_timer = want;
}

/// 端送りの 1 コマ（#1257）。`WM_TIMER` から呼ぶ。
///
/// 送ったぶんは掴んだタブの移動量へも効かせ直す — 配置が左へずれるので、差分を据え置くと
/// 掴んだタブだけが帯と一緒に流れていく。
pub(crate) fn on_drag_scroll_tick(state: &mut TabState, window: HWND) {
    let Some(dir) = state
        .drag
        .as_ref()
        .and_then(|d| scroll::drag_scroll_dir(&state.geometry, d.pointer_x))
    else {
        sync_drag_scroll_timer(state, window);
        return;
    };
    let moved = scroll::set_scroll(
        state,
        state.scroll_x + scroll::drag_step_delta(dir, state.dpi),
    );
    if let Some(drag) = &mut state.drag {
        drag.dx = drag.pointer_x + state.scroll_x - drag.origin_x;
    }
    if !moved {
        // 端に着いた ＝ これ以上送れない。タイマーは畳む（次に反対へ運べば張り直る）。
        sync_drag_scroll_timer(state, window);
        return;
    }
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
}

/// `pt` の下にあるタブ。**タブの矩形からポインタを引くのはこの 1 か所だけ。**
///
/// 帯の付属物（+ ボタン #679・シェブロン #1257）の上と、窓の外は「タブではない」。窓の外を
/// 弾かないと、横スクロールで切れているタブが付属物の隙間から掴めてしまう — 見えていない
/// タブが閉じたり選ばれたりする。
pub(crate) fn tab_at(state: &TabState, pt: POINT) -> Option<usize> {
    if hits_new_tab_button(state, pt) || hits_scroll_button(state, pt).is_some() {
        return None;
    }
    if pt.x < state.geometry.viewport_left || pt.x >= state.geometry.viewport_right {
        return None;
    }
    state
        .layouts
        .iter()
        .position(|l| unsafe { PtInRect(&l.tab_rect, pt).as_bool() })
}

/// `pt` が新規タブ(+)ボタン（#679）の上か。
pub(crate) fn hits_new_tab_button(state: &TabState, pt: POINT) -> bool {
    let rect = new_tab_button::rect_for(
        &state.layouts,
        &state.geometry,
        state.client_width,
        state.dpi,
    );
    unsafe { PtInRect(&rect, pt).as_bool() }
}

/// `pt` が横スクロールのシェブロン（#1257）の上なら、その向き。
///
/// 端に着いて押しても動かないシェブロンも `Some` を返す。「タブではない」ことは可否と無関係で、
/// ここで `None` にすると下のタブを掴んでしまう。
pub(crate) fn hits_scroll_button(state: &TabState, pt: POINT) -> Option<ScrollDir> {
    if !state.geometry.overflow {
        return None;
    }
    [ScrollDir::Left, ScrollDir::Right]
        .into_iter()
        .find(|&dir| {
            let rect = scroll::button_rect(dir, state.client_width, state.dpi);
            unsafe { PtInRect(&rect, pt).as_bool() }
        })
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
    // 中止したはずの新規タブが開いてしまう。シェブロン（#1257）も同じ。
    state.pressed_new_tab = false;
    state.pressed_scroll = None;
    // 掴んだ状態を捨てたので端送りも止める（残すと帯だけが動き続ける）。
    sync_drag_scroll_timer(state, window);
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
            || state.hovered_scroll.is_some()
        {
            state.hovered_tab_index = None;
            state.hovered_close_index = None;
            state.hovered_new_tab = false;
            state.hovered_scroll = None;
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
        // 帯の付属物（+ #679 / シェブロン #1257）の押下ではタブを掴まない（ドラッグ並べ替えの
        // 開始点にしない）。判定の順序は [`tab_at`] と揃える。
        state.pressed_new_tab = hits_new_tab_button(state, pt);
        state.pressed_scroll = hits_scroll_button(state, pt);
        state.pressed_tab_index = tab_at(state, pt);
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
        let pressed_scroll = state.pressed_scroll.take();
        state.press_origin = None;
        // 掴んだ状態を回収したので端送りも畳む（#1257）。
        sync_drag_scroll_timer(state, window);
        let _ = ReleaseCapture();
        let pt = lparam_to_point(lparam);

        // 横スクロールのシェブロン（#1257）。+ と同じく、押したボタンの上で離したときだけ効かせる。
        if let Some(dir) = pressed_scroll {
            if hits_scroll_button(state, pt) == Some(dir) {
                let delta = scroll::step_delta(&state.layouts, &state.geometry, dir);
                if scroll::set_scroll(state, state.scroll_x + delta) {
                    let _ =
                        windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                }
            }
            return LRESULT(0);
        }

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

        let released_on = tab_at(state, pt);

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
    let target = drag::drop_index(&state.layouts, drag.index, drag.dx, &state.geometry);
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
/// 判定は押下・ホバーと同じ [`tab_at`]。帯の付属物の上や窓の外で**見えていないタブ**を
/// 閉じてしまわないための共通の関門で、中クリックは取り返しが付かないぶん効き目が大きい。
pub(crate) fn close_target(state: &TabState, pt: POINT) -> Option<usize> {
    tab_at(state, pt)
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
    // 端で切れているタブを選んだら、まるごと見えるところまで送る（#1257）。
    scroll::set_scroll(
        state,
        state.scroll_x + scroll::into_view_delta(&state.layouts, &state.geometry, index),
    );
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    AppMessage::TabSelected {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        tab_index: index,
    }
}

/// WM_MOUSEWHEEL ハンドラ。帯を横へ送る（#1257）。
///
/// ホイールはフォーカスを持つ窓へ届くが、このバーはフォーカスを取らない。カーソルの下が
/// タブバーのときだけ宛先を振り替えているのはメッセージループ側
/// （[`retarget_wheel`](super::retarget_wheel)）で、ここへ来た時点で「バーの上で回した」ことは
/// 確定している。
pub(crate) unsafe fn handle_mouse_wheel(
    state: &mut TabState,
    window: HWND,
    wparam: WPARAM,
) -> LRESULT {
    let wheel = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    let (delta, accum) = scroll::wheel_delta(wheel, state.wheel_accum, state.dpi);
    state.wheel_accum = accum;
    if scroll::set_scroll(state, state.scroll_x + delta) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
    }
    LRESULT(0)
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
