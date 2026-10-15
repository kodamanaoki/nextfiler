use super::scroll::{self, ScrollDir};
use super::state::{CrossDrag, TabDrag, TabDropTarget, TabHoverTarget, TabState};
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

/// WM_MOUSEMOVE ハンドラー。ホバー状態を更新し、必要に応じて再描画する。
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

        // ×ボタン上にカーソルがあるか確認（ロック中のタブには × が無いので出さない、#1395）。
        let new_close = new_tab.filter(|&i| hits_close_button(state, i, pt));

        // 付属物 → タブ本体の優先順で 1 つに畳む（3 者は幾何的に排他だが、順序を明示して
        // おけば当たり判定が将来重なっても 2 か所が同時に光ることはない）。
        let target = if on_new_tab {
            Some(TabHoverTarget::NewTab)
        } else if let Some(dir) = on_scroll {
            Some(TabHoverTarget::Scroll(dir))
        } else {
            new_tab.map(TabHoverTarget::Tab)
        };
        // フェード（#682）が再描画とタイマーまで面倒を見る。
        let hc = state.colors.high_contrast;
        state.hover.set_target(window, target, hc);
        state.close_hover.set_target(window, new_close, hc);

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
        abandon_cross_drag(state);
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
                cross: None,
                split: false,
            });
        }
    }
    // 反対ペインの帯の上に居るか（#1417）。居る間は端送りを止める（下の同期が見る）。
    track_cross_drag(state, window, pt);
    // 一覧の右端（2 ペイン化の落とし先、#1497）の上に居るか。帯の上なら問わない。
    track_split_drag(state, window, pt);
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
    // 反対ペインの帯・一覧の右端の上に居る間（#1417 / #1497）は送らない——そこは「もっと先へ
    // 落としたい」ではなく帯の外へ運び出している最中で、送ると自分の帯が勝手に流れ続ける。
    let want = state.drag.as_ref().is_some_and(|d| {
        !d.is_carried_out()
            && scroll::drag_scroll_dir(&state.geometry, d.pointer_x)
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
        .filter(|d| !d.is_carried_out())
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

// ============================================================
// ファイルドラッグ中のタブ自動切替（#1498）
// ============================================================

/// `pt` に滞留したときに切り替える先のタブ。切り替えるものが無ければ `None`。
///
/// 当たり判定は帯の唯一の入口 [`tab_at`]（8.0）なので、+ ボタン・シェブロンの上と窓の外では
/// 切り替わりません。**選択中のタブも対象外**——見えている場所が変わらない切替に意味が無い
/// のに加えて、これが「1 度切り替えたらそこでは二度と発火しない」歯止めそのものになる
/// （切り替えるとそのタブが選択中になるため）。
pub(crate) fn hover_switch_target(state: &TabState, pt: POINT) -> Option<usize> {
    let index = tab_at(state, pt)?;
    (state.selected_index != Some(index)).then_some(index)
}

/// ファイルドラッグが帯の上を通過中（`NFTB_DRAG_OVER`）。滞留先を追い、変わったときだけ
/// 自動切替タイマーを張り直す（同じタブに留まっている間は数え直させない）。
///
/// 戻り値は **`pt` の下のタブ**（#1730 の直接ドロップの宛先）。自動切替の対象
/// （[`hover_switch_target`]）とは別物で、こちらは**選択中のタブも返す**——見えている場所へ
/// 落とすのは意味のある操作なので、可否は宛先の門番（`evaluate_drop` の `Redundant` 判定）に
/// 決めさせる。当たり判定は帯の唯一の入口 [`tab_at`] のままなので、+ ボタン・シェブロンの上と
/// 窓の外はどちらの用途でも「タブではない」。
pub(crate) fn on_drag_over(state: &mut TabState, window: HWND, pt: POINT) -> Option<usize> {
    // 滞留中の合図として hover を出す。OLE ドラッグ中はこのバーへ `WM_MOUSEMOVE` が届かない
    // ので、ここで動かさないと 700ms のあいだ何の反応も無い帯を見せることになる。
    sync_drag_hover_highlight(state, window, pt);

    // 発火時に引き直すため、滞留している点そのものを覚えておく（配置が動きうるため）。
    state.drag_hover_pt = pt;
    let target = hover_switch_target(state, pt);
    if rearms_switch_timer(state.drag_hover_tab, target) {
        state.drag_hover_tab = target;
        arm_drag_switch_timer(state, window);
    }
    tab_at(state, pt)
}

/// 滞留位置の強調（hover）を `pt` へ合わせる（#1498）。
///
/// 切替対象（[`hover_switch_target`]）ではなく [`tab_at`] で決める——hover は「いまどのタブを
/// 指しているか」の表示なので、そのタブが選択中でも強調は出す（マウスの hover と同じ）。
fn sync_drag_hover_highlight(state: &mut TabState, window: HWND, pt: POINT) {
    let hc = state.colors.high_contrast;
    let hovered = tab_at(state, pt).map(TabHoverTarget::Tab);
    state.hover.set_target(window, hovered, hc);
}

/// 滞留先が変わったか ＝ 自動切替タイマーを張り直すか（#1498）。
///
/// **同じタブに留まっている間は張り直さない。** `SetTimer` は同じ ID なら数え直しになるので、
/// `DragOver` のたびに張り直すと**ポインタが 1px でも震えている限り永久に発火しない**
/// （OLE は移動のたびに `DragOver` を呼ぶ）。
fn rearms_switch_timer(current: Option<usize>, target: Option<usize>) -> bool {
    current != target
}

/// 滞留先（#1498）を捨ててタイマーを畳む。**タブの増減・並べ替えの前後で呼ぶ**
/// （[`forget_press`](super::TabControl::forget_press) 経由）。
///
/// [`TabState::drag_hover_tab`] は表示順の index なので、並びが変わったまま 700ms が経つと
/// **別のタブへ切り替わる**。hover は [`move_tab`] 側が `clear` で畳むのでここでは触らない。
///
/// [`move_tab`]: crate::presentation::components::specs::TabControlOperation::move_tab
pub(crate) fn forget_drag_hover(state: &mut TabState, window: HWND) {
    state.drag_hover_tab = None;
    arm_drag_switch_timer(state, window);
}

/// ファイルドラッグが帯から外れた / 終わった（`NFTB_DRAG_LEAVE`）。
///
/// hover をここで消すのは、OLE ドラッグ中は `WM_MOUSELEAVE` も届かないため
/// （[`handle_mouse_leave`] は通らない）。
pub(crate) fn on_drag_leave(state: &mut TabState, window: HWND) {
    let hc = state.colors.high_contrast;
    state.hover.set_target(window, None, hc);
    forget_drag_hover(state, window);
}

/// 自動切替タイマー（#1498）を [`TabState::drag_hover_tab`] へ合わせる。
///
/// 滞留先が**変わったとき**と発火後にだけ呼ぶ。`SetTimer` は同じ ID なら張り直し＝数え直しに
/// なるので、滞留中に呼ぶといつまでも発火しない。
fn arm_drag_switch_timer(state: &mut TabState, window: HWND) {
    let want = state.drag_hover_tab.is_some();
    // HWND を持たないダミー（単体テスト）は状態だけ持ち、OS のタイマーには触らない。
    if !window.0.is_null() {
        unsafe {
            if want {
                SetTimer(
                    Some(window),
                    super::DRAG_SWITCH_TIMER_ID,
                    crate::presentation::constants::drag::SPRING_DELAY_MS,
                    None,
                );
            } else if state.drag_switch_timer {
                let _ = KillTimer(Some(window), super::DRAG_SWITCH_TIMER_ID);
            }
        }
    }
    state.drag_switch_timer = want;
}

/// 自動切替タイマーの発火（#1498）。親へ送るべき通知を返す。
///
/// **`SetTimer` は周期的**なので、滞留先を取り出したら必ずタイマーを畳む（1 回きり）。
/// [`select_tab`] と同じく送出とは分けてある——親はこの通知の中でこのバーの選択を書き換える。
///
/// **張ってから配置が動いていないかを、滞留していた点で引き直して確かめる**（一覧のスプリング
/// [`on_spring_tick`] が「対象がまだフォルダー行か」を確かめてから遷移するのと同じ）。
/// キャプション更新（`set_item_text`）・リサイズ・DPI 変更はタブの増減を伴わないので
/// [`forget_press`](super::TabControl::forget_press) を通らず、ポインタが静止していれば次の
/// `DragOver` も来ない。index だけを信じると**カーソルの下に無いタブ**へ切り替わる。
///
/// 別のタブへずれていたら、その点の滞留として数え直す（動いた先で 700ms 待てば切り替わる）。
/// ここで発火させないだけにすると、ポインタを動かすまで二度と切り替わらない。
///
/// [`on_spring_tick`]: crate::presentation::itemviews::item_list_view
pub(crate) fn take_drag_switch_message(state: &mut TabState, window: HWND) -> Option<AppMessage> {
    let pending = state.drag_hover_tab.take();
    arm_drag_switch_timer(state, window);
    // 何も滞留していないのに発火した（＝取りこぼしたタイマー）なら、ここで畳んで終わり。
    // 滞留を作り直すと、離脱（`NFTB_DRAG_LEAVE`）で消したはずの切替が生き返る。
    let tab_index = pending?;

    let current = hover_switch_target(state, state.drag_hover_pt);
    if current != Some(tab_index) {
        // 強調も引き直した点へ合わせる。**この分岐へ来る前提はポインタの静止**なので、
        // 次の `DragOver` が来て自己修復することを当てにできない（放っておくと、ずれる前の
        // タブを光らせたまま別のタブへの切替を数えることになる）。
        sync_drag_hover_highlight(state, window, state.drag_hover_pt);
        state.drag_hover_tab = current;
        arm_drag_switch_timer(state, window);
        return None;
    }
    Some(AppMessage::TabDragHoverSwitch {
        pane_index: pane_index_of(window),
        tab_index,
    })
}

/// この帯が属するペインの index。帯はコントロール ID でしか自分の側を知らない。
pub(crate) fn pane_index_of(bar: HWND) -> usize {
    let ctrl_id = unsafe { GetWindowLongPtrW(bar, GWLP_ID) } as i32;
    ctrl_id_to_pane_idx(ctrl_id)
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

/// `pt` が `index` のタブの × ボタンの上か（#1395）。
///
/// **ロック中のタブは常に `false`。** × を出していない（[`draw_tab`](super::renderer::draw_tab)）
/// ので、矩形だけ見ると素通りしてしまう——hover のホバー判定（[`handle_mouse_move`]）と
/// 実際のクローズ判定（[`handle_lbutton_up`]）の両方がここを通るので、判定を 1 か所に閉じる。
pub(crate) fn hits_close_button(state: &TabState, index: usize, pt: POINT) -> bool {
    if state.items.get(index).is_some_and(|item| item.locked) {
        return false;
    }
    let Some(layout) = state.layouts.get(index) else {
        return false;
    };
    unsafe { PtInRect(&layout.close_btn_rect, pt).as_bool() }
}

/// 押下点からの移動がドラッグ開始と見なせるか。
fn exceeds_drag_threshold(origin: POINT, pt: POINT) -> bool {
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (pt.x - origin.x).abs() > cx || (pt.y - origin.y).abs() > cy
}

/// WM_CAPTURECHANGED ハンドラー。キャプチャを奪われたら**押下ごと**中止する（#901）。順序は変えない。
///
/// ドラッグだけ捨てて押下を残すと中止になっていない: 奪った側が解放してポインタが戻れば
/// 残った開始点から [`update_drag`] がドラッグを再開できるし、そのまま `WM_LBUTTONUP` が
/// 届けば通常のクリック経路に入り、中止したはずのタブを選択／クローズしてしまう。
///
/// 自分から解放したときもこのハンドラーは同期で呼ばれるが、[`handle_lbutton_up`] が
/// `ReleaseCapture` の**前に**必要な値をすべて回収するので、そのときここは素通りになる。
pub(crate) fn handle_capture_changed(state: &mut TabState, window: HWND) -> LRESULT {
    // 反対ペインへ運んでいる途中なら相手の目印も畳ませる（#1417）。
    abandon_cross_drag(state);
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

/// WM_MOUSELEAVE ハンドラー。ホバー状態をクリアして再描画する。
pub(crate) unsafe fn handle_mouse_leave(state: &mut TabState, window: HWND) -> LRESULT {
    let hc = state.colors.high_contrast;
    state.hover.set_target(window, None, hc);
    state.close_hover.set_target(window, None, hc);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// hover のフェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_hover_fade_tick(state: &mut TabState, window: HWND) {
    state.hover.tick(window);
}

/// × ボタンの hover フェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_close_fade_tick(state: &mut TabState, window: HWND) {
    state.close_hover.tick(window);
}

/// WM_LBUTTONDOWN ハンドラー。押下タブを記録してマウスキャプチャを取得する。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        // キャプチャ取得を先に済ませる。奪い返しは WM_CAPTURECHANGED を同期で呼ぶことがあり、
        // そのハンドラーは押下ごと中止するので、あとに置くと今の押下を自分で消してしまう（#901）。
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

/// WM_LBUTTONUP ハンドラー。タブ選択または閉じる操作を確定する。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        // 押下・ドラッグの状態は `ReleaseCapture` より**先に**回収する。解放は
        // WM_CAPTURECHANGED を同期で呼び、そのハンドラーは（奪われた場合と区別が付かないので）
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
            // 反対ペインの帯の上で離したらペイン間移動／複製（#1417）。落とし先は離した点で
            // 引き直す——最後の `WM_MOUSEMOVE` から動いていることがある。
            if let Some(message) = finish_cross_drag(window, &drag, pt) {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                send_to_parent(window, message);
                return LRESULT(0);
            }
            // 一覧の右端で離したら 2 ペイン化（#1497）。並べ替えより先に見る——帯の外で
            // 離した点は並べ替えでは端のスロットへ丸められてしまう。
            if let Some(message) = finish_split_drag(window, &drag, pt) {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                send_to_parent(window, message);
                return LRESULT(0);
            }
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
            if hits_close_button(state, pressed, pt) {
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

/// 反対ペインの帯の上で離したなら、親へ送るペイン間移動／複製の通知を返す（#1417）。
///
/// 目印は**ここで必ず畳ませる**（運んでいた相手と、離した点で引き直した相手の両方）。
/// 引き直しの問い合わせ自体が相手に目印を立てるので、通知の前に倒しておかないと
/// タブが増えた帯に縦線が残る。
fn finish_cross_drag(window: HWND, drag: &TabDrag, pt: POINT) -> Option<AppMessage> {
    if window.0.is_null() {
        return None;
    }
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    let bar = super::other_tab_bar_at(window, screen_pt);
    let target = bar.and_then(|bar| super::query_cross_drop(bar, screen_pt));
    if let Some(cross) = drag.cross {
        super::send_cross_leave(cross.bar);
    }
    if let Some(bar) = bar {
        super::send_cross_leave(bar);
    }
    let (bar, target) = (bar?, target?);
    Some(AppMessage::TabDroppedOnPane {
        from_pane: pane_index_of(window),
        tab_index: drag.index,
        to_pane: pane_index_of(bar),
        target,
    })
}

/// 一覧の右端で離したなら、親へ送る 2 ペイン化の通知を返す（#1497）。
///
/// 落とし先は**離した点で親に問い直す**（最後の `WM_MOUSEMOVE` から動いていることがある）。
/// 問い合わせは目印を出し直すので、答えを得たら必ず消す。親は受け取った通知でもう一度
/// 判定するので、ここの答えは「並べ替えとどちらへ流すか」を決めるだけ。
fn finish_split_drag(window: HWND, drag: &TabDrag, pt: POINT) -> Option<AppMessage> {
    if window.0.is_null() || drag.cross.is_some() {
        crate::presentation::components::split_drop_overlay::hide();
        return None;
    }
    let screen_pt = to_screen(window, pt);
    let over = query_split(window, screen_pt);
    crate::presentation::components::split_drop_overlay::hide();
    over.then(|| AppMessage::TabDroppedToSplit {
        from_pane: pane_index_of(window),
        tab_index: drag.index,
        screen_pt,
    })
}

/// ドラッグ中のポインタが一覧の右端（2 ペイン化の落とし先、#1497）の上にあるかを親に問い、
/// [`TabDrag::split`] に控える。目印の出し入れは親が問い合わせの中で行う。
///
/// 反対ペインの帯の上（#1417）に居る間は問わない（そちらが落とし先）——その場合、前に
/// 出ていた目印は消す。HWND を持たないダミー（単体テスト）では何もしない。
fn track_split_drag(state: &mut TabState, window: HWND, pt: POINT) {
    if window.0.is_null() {
        return;
    }
    let Some(drag) = state.drag.as_mut() else {
        return;
    };
    if drag.cross.is_some() {
        if std::mem::take(&mut drag.split) {
            crate::presentation::components::split_drop_overlay::hide();
        }
        return;
    }
    drag.split = query_split(window, to_screen(window, pt));
}

/// 親に、スクリーン座標 `screen_pt` が 2 ペイン化の落とし先かを尋ねる（#1497）。
/// 副作用として親は目印を出す／消す。
fn query_split(window: HWND, screen_pt: POINT) -> bool {
    let Ok(parent) = (unsafe { GetParent(window) }) else {
        return false;
    };
    send_app_message(parent, AppMessage::TabSplitHover { screen_pt }).0 == 1
}

fn to_screen(window: HWND, pt: POINT) -> POINT {
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    screen_pt
}

/// ドラッグ中のポインタが反対ペインの帯の上にあるかを追い、相手へ目印を出させる（#1417）。
///
/// 帯が変わった・外れたときは、前の相手へ `NFTB_TAB_DRAG_LEAVE` を送る。HWND を持たない
/// ダミー（単体テスト）では何もしない。
fn track_cross_drag(state: &mut TabState, window: HWND, pt: POINT) {
    if window.0.is_null() {
        return;
    }
    let Some(drag) = state.drag.as_mut() else {
        return;
    };
    let mut screen_pt = pt;
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut screen_pt);
    }
    let next = super::other_tab_bar_at(window, screen_pt).and_then(|bar| {
        super::query_cross_drop(bar, screen_pt).map(|target| CrossDrag { bar, target })
    });
    if let Some(prev) = drag.cross
        && next.is_none_or(|n| n.bar != prev.bar)
    {
        super::send_cross_leave(prev.bar);
    }
    drag.cross = next;
}

/// 反対ペインへ運んでいる途中のドラッグをやめる（#1417）。相手の目印を畳ませ、
/// [`TabDrag::cross`] を倒す。ドラッグそのものは呼び出し側が捨てる。
///
/// **ドラッグが終わる全経路（離した・キャプチャを奪われた・ボタンが離れていた・
/// タブの増減）から呼ぶ。** 1 つでも漏れると、相手の帯に挿入位置の縦線が居座る。
///
/// 一覧の右端の目印（#1497）もここで消す。**親へは送らない**——この関数は親が
/// `&mut WindowState` を借りている最中（`TabControl::forget_press`）にも呼ばれるので、
/// 目印は `WindowState` を見ない [`split_drop_overlay::hide`] で直接消す。
///
/// [`split_drop_overlay::hide`]: crate::presentation::components::split_drop_overlay::hide
pub(crate) fn abandon_cross_drag(state: &mut TabState) {
    if let Some(cross) = state.drag.as_mut().and_then(|d| d.cross.take()) {
        super::send_cross_leave(cross.bar);
    }
    if let Some(drag) = state.drag.as_mut()
        && std::mem::take(&mut drag.split)
    {
        crate::presentation::components::split_drop_overlay::hide();
    }
}

/// 反対ペインから掴まれたタブが `pt`（この帯のクライアント座標）の上にあるときの落とし先
/// （#1417）。+ ボタンの上なら複製、それ以外の帯の上なら移動先のスロット。
///
/// **シェブロン（横スクロールの左右ボタン、#1257）の上は `None`。** シェブロンはタブが
/// 収まらない帯の `viewport_left..viewport_right` の外に立つので、ここで弾かないと
/// 見えていないタブの手前・奥へ挿す位置が計算されてしまう。
pub(crate) fn cross_drop_target(state: &TabState, pt: POINT) -> Option<TabDropTarget> {
    if pt.x < 0 || pt.x >= state.client_width {
        return None;
    }
    if hits_new_tab_button(state, pt) {
        return Some(TabDropTarget::NewTab);
    }
    if pt.x < state.geometry.viewport_left || pt.x >= state.geometry.viewport_right {
        return None;
    }
    Some(TabDropTarget::Slot(drag::cross_drop_slot(
        &state.layouts,
        pt.x,
    )))
}

/// `NFTB_TAB_DRAG_OVER`（#1417）。落とし先を求め、変わったときだけ目印を描き直す。
pub(crate) fn on_cross_drag_over(
    state: &mut TabState,
    window: HWND,
    pt: POINT,
) -> Option<TabDropTarget> {
    let target = cross_drop_target(state, pt);
    set_cross_drop_hint(state, window, target);
    target
}

/// `NFTB_TAB_DRAG_LEAVE`（#1417）。目印を畳む。
pub(crate) fn on_cross_drag_leave(state: &mut TabState, window: HWND) {
    set_cross_drop_hint(state, window, None);
}

fn set_cross_drop_hint(state: &mut TabState, window: HWND, hint: Option<TabDropTarget>) {
    if state.cross_drop_hint == hint {
        return;
    }
    state.cross_drop_hint = hint;
    if !window.0.is_null() {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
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

/// WM_MBUTTONUP ハンドラー。中ボタンでタブを閉じる。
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

/// WM_MOUSEWHEEL ハンドラー。帯を横へ送る（#1257）。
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::tab_control::state::TabLayout;
    use windows::Win32::Foundation::RECT;

    /// 幅 100 のタブ 3 枚を [0,300) に並べ、帯の幅は 400 の状態。
    ///
    /// 帯を広く取るのは + ボタン（#679）がタブ列と重ならないようにするため——狭いと
    /// 右端へクランプされた + が末尾タブに被り、当たり判定の意図が読めないテストになる。
    fn strip_of_three(selected: usize) -> TabState {
        let layouts = (0..3)
            .map(|i| {
                let rect = RECT {
                    left: i * 100,
                    top: 0,
                    right: i * 100 + 100,
                    bottom: 32,
                };
                TabLayout {
                    tab_rect: rect,
                    icon_rect: rect,
                    text_rect: rect,
                    close_btn_rect: rect,
                }
            })
            .collect();
        TabState {
            client_width: 400,
            layouts,
            items: (0..3)
                .map(|_| super::super::state::TabItem {
                    caption: String::new(),
                    icon: None,
                    loading: false,
                    locked: false,
                    color: None,
                })
                .collect(),
            geometry: super::super::scroll::StripGeometry {
                viewport_left: 0,
                viewport_right: 400,
                overflow: false,
                max_scroll: 0,
            },
            selected_index: Some(selected),
            ..Default::default()
        }
    }

    fn pt(x: i32) -> POINT {
        POINT { x, y: 16 }
    }

    /// ロック中のタブ（#1395）の × 矩形は当たらない。× を出していない
    /// （[`draw_tab`](super::renderer::draw_tab)）ので、素の矩形判定のままだと見えていない
    /// × を押した扱いになる。
    #[test]
    fn locked_tab_close_button_not_hit() {
        let mut state = strip_of_three(0);
        // タブ 1（[100,200)）をロック中にする。
        state.items[1].locked = true;

        let close_rect_center = pt(150);
        assert!(
            !hits_close_button(&state, 1, close_rect_center),
            "ロック中のタブでは × に当たらない"
        );
        assert!(
            hits_close_button(&state, 0, pt(50)),
            "対照: ロックされていないタブの × には当たる"
        );
    }

    /// 別のタブの上でだけ切り替わる。**選択中のタブは対象外**——切り替える先が無いのに加えて、
    /// これが「1 度切り替えたらそこでは二度と発火しない」歯止めそのものになる（#1498）。
    #[test]
    fn hover_switch_targets_another_tab_but_not_the_selected_one() {
        let state = strip_of_three(0);
        assert_eq!(hover_switch_target(&state, pt(150)), Some(1));
        assert_eq!(hover_switch_target(&state, pt(250)), Some(2));
        assert_eq!(
            hover_switch_target(&state, pt(50)),
            None,
            "選択中のタブでは切り替えない"
        );
    }

    /// 判定は帯の唯一の当たり判定 [`tab_at`]（8.0）を通る。+ ボタンの上・タブ列より右の余白では
    /// 切り替わらない。ここを自前のヒットテストにすると、入口の数だけ取りこぼしが再発する。
    #[test]
    fn hover_switch_ignores_the_bar_furniture_and_the_empty_space() {
        let state = strip_of_three(0);
        // + ボタンは末尾タブの右（[300+gap, …]）。その中心はタブではない。
        let button = new_tab_button::rect_for(
            &state.layouts,
            &state.geometry,
            state.client_width,
            state.dpi,
        );
        let center = (button.left + button.right) / 2;
        assert_eq!(
            hover_switch_target(&state, pt(center)),
            None,
            "+ ボタンの上"
        );
        assert_eq!(hover_switch_target(&state, pt(390)), None, "タブが無い余白");
    }

    /// 横スクロールで窓の外へ出たタブは「タブではない」（#1257 の規則をそのまま引く）。
    /// 見えていないタブへドラッグだけで切り替わってしまわないための関門。
    #[test]
    fn hover_switch_does_not_reach_a_tab_outside_the_viewport() {
        let mut state = strip_of_three(2);
        // 窓を [120,400) に狭め、先頭タブ [0,100) を窓の外（左シェブロンの裏）に置く。
        state.geometry = super::super::scroll::StripGeometry {
            viewport_left: 120,
            viewport_right: 400,
            overflow: true,
            max_scroll: 200,
        };
        assert_eq!(hover_switch_target(&state, pt(50)), None, "窓の外のタブ");
        assert_eq!(
            hover_switch_target(&state, pt(150)),
            Some(1),
            "窓の中のタブ"
        );
    }

    /// 滞留先が変わったときだけタイマーを張り直す（#1498）。
    ///
    /// 同じタブに留まっている間に張り直すと `SetTimer` が数え直しになり、ポインタが震えている
    /// 限り**永久に発火しない**。逆に、変わったのに張り直さないと前のタブの尺で切り替わる。
    #[test]
    fn the_switch_timer_is_rearmed_only_when_the_hovered_tab_changes() {
        let cases: &[(Option<usize>, Option<usize>, bool, &str)] = &[
            (None, Some(1), true, "帯へ入った"),
            (Some(1), Some(1), false, "同じタブに留まっている"),
            (Some(1), Some(2), true, "隣のタブへ移った"),
            (Some(1), None, true, "タブの外（+ ボタン・余白）へ出た"),
            (None, None, false, "タブの外に留まっている"),
        ];
        for (current, target, expected, why) in cases {
            assert_eq!(rearms_switch_timer(*current, *target), *expected, "{why}");
        }
    }

    /// `NFTB_DRAG_OVER` の追随。ダミー HWND なので OS のタイマーには触らず、状態だけが動く。
    #[test]
    fn dragging_across_the_strip_follows_the_hovered_tab() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        assert_eq!(state.drag_hover_tab, Some(1));
        assert!(state.drag_switch_timer, "滞留を数え始める");

        on_drag_over(&mut state, window, pt(160));
        assert_eq!(state.drag_hover_tab, Some(1), "同じタブの中の移動");
        assert!(state.drag_switch_timer);

        on_drag_over(&mut state, window, pt(250));
        assert_eq!(state.drag_hover_tab, Some(2), "隣のタブへ移った");

        on_drag_over(&mut state, window, pt(50));
        assert_eq!(state.drag_hover_tab, None, "選択中のタブの上では止める");
        assert!(!state.drag_switch_timer, "数えるのをやめる");
    }

    /// `NFTB_DRAG_OVER` が返す「直接ドロップの宛先」（#1730）は、自動切替の対象とは別物。
    ///
    /// **選択中のタブも返す**——見えている場所へ落とすのは意味のある操作で、無意味なら宛先の
    /// 門番（`evaluate_drop` の `Redundant`）が禁止カーソルを出す。ここで落とすと、いま見えて
    /// いるフォルダーへだけドロップできないという歯抜けになる。当たり判定そのものは `tab_at`
    /// と同じなので、+ ボタン・余白・窓の外は「タブではない」ままになる。
    #[test]
    fn dragging_across_the_strip_reports_the_tab_under_the_pointer() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        assert_eq!(on_drag_over(&mut state, window, pt(150)), Some(1));
        assert_eq!(
            on_drag_over(&mut state, window, pt(50)),
            Some(0),
            "選択中のタブも宛先になる（自動切替の対象ではないだけ）"
        );
        assert_eq!(
            state.drag_hover_tab, None,
            "自動切替は従来どおり選択中のタブでは数えない"
        );
        assert_eq!(
            on_drag_over(&mut state, window, pt(390)),
            None,
            "タブが無い余白は宛先にならない"
        );
    }

    /// 帯から外れた／ドロップした（`NFTB_DRAG_LEAVE`）ら滞留を畳む。OLE ドラッグ中は
    /// `WM_MOUSELEAVE` が届かないので、ここで畳まないとタイマーも hover も残る。
    #[test]
    fn leaving_the_bar_stops_the_switch_timer() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        assert!(state.drag_switch_timer);

        on_drag_leave(&mut state, window);
        assert_eq!(state.drag_hover_tab, None);
        assert!(!state.drag_switch_timer);
    }

    /// 発火は 1 回きり。`SetTimer` は周期的なので、滞留先を取り出したらタイマーを畳む——
    /// 畳まないと滞留し続けている間 700ms ごとにタブが切り替わり続ける。
    #[test]
    fn firing_the_switch_consumes_the_hovered_tab() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        on_drag_over(&mut state, window, pt(150));
        let message = take_drag_switch_message(&mut state, window);
        assert!(
            matches!(
                message,
                Some(AppMessage::TabDragHoverSwitch { tab_index: 1, .. })
            ),
            "滞留していたタブへの切替を親へ渡す"
        );
        assert_eq!(state.drag_hover_tab, None);
        assert!(!state.drag_switch_timer);

        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "取り出したあとの発火では何も送らない"
        );
    }

    /// タイマーを張ってから**配置が動いた**ら、その index では発火しない（レビュー P2）。
    ///
    /// キャプション更新（`set_item_text`）・リサイズ・DPI 変更はタブの増減を伴わないので
    /// `forget_press` を通らず、ポインタが静止していれば次の `DragOver` も来ない。index だけを
    /// 信じると**カーソルの下に無いタブ**へ切り替わる。滞留していた点を引き直して確かめ、
    /// ずれていたらその点の滞留として数え直す。
    #[test]
    fn a_layout_shift_under_a_still_pointer_does_not_switch_to_the_old_index() {
        let mut state = strip_of_three(0);
        let window = HWND(std::ptr::null_mut());

        // x=150 はタブ 1 の上。ここで滞留を始める。
        on_drag_over(&mut state, window, pt(150));
        assert_eq!(state.drag_hover_tab, Some(1));

        // 先頭タブのキャプションが伸びて配置が右へ 100 ずれた ＝ x=150 の下はタブ 0 になる。
        for layout in &mut state.layouts[1..] {
            layout.tab_rect.left += 100;
            layout.tab_rect.right += 100;
        }
        state.layouts[0].tab_rect.right += 100;

        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "ずれた先（選択中のタブ 0）へは切り替えない"
        );
        assert_eq!(
            state.drag_hover_tab, None,
            "その点はもう切替対象ではないので数え直しも起きない"
        );

        // 別のタブへずれた場合は、その点の滞留として数え直す（動いた先で 700ms 待てば切り替わる）。
        let mut state = strip_of_three(0);
        on_drag_over(&mut state, window, pt(150));
        for layout in &mut state.layouts {
            layout.tab_rect.left -= 100;
            layout.tab_rect.right -= 100;
        }
        assert!(
            take_drag_switch_message(&mut state, window).is_none(),
            "古い index では発火しない"
        );
        assert_eq!(
            state.drag_hover_tab,
            Some(2),
            "いまその点にあるタブの滞留として数え直す"
        );
        assert!(state.drag_switch_timer);
    }

    /// 配置がずれたら**強調も引き直す**（レビュー P3）。
    ///
    /// この分岐へ来る前提はポインタの静止なので、次の `NFTB_DRAG_OVER` による自己修復を
    /// 当てにできない。放っておくと、ずれる前のタブを光らせたまま別のタブへの切替を数える。
    #[test]
    fn a_layout_shift_moves_the_highlight_with_the_dwell() {
        let window = HWND(std::ptr::null_mut());
        // (配置のずらし幅, 期待する強調, なぜ)
        let cases: &[(i32, Option<TabHoverTarget>, &str)] = &[
            (
                -100,
                Some(TabHoverTarget::Tab(2)),
                "隣のタブへずれた（切替を数え直す先と一致させる）",
            ),
            (
                100,
                Some(TabHoverTarget::Tab(0)),
                "選択中タブへずれた（切替対象ではないが、指しているタブは光らせる）",
            ),
            (
                -10_000,
                None,
                "タブ列ごと窓の外へ出た（指しているタブが無い）",
            ),
        ];
        for (dx, expected, why) in cases {
            let mut state = strip_of_three(0);
            on_drag_over(&mut state, window, pt(150));
            assert_eq!(state.hover.target(), Some(TabHoverTarget::Tab(1)));

            for layout in &mut state.layouts {
                layout.tab_rect.left += dx;
                layout.tab_rect.right += dx;
            }
            let _ = take_drag_switch_message(&mut state, window);

            assert_eq!(state.hover.target(), *expected, "{why}");
        }
    }
}
