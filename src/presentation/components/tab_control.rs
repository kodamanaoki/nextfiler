use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::constants::layout::{TAB_CONTROL_HEIGHT, TAB_MIN_WIDTH};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HICON, HMENU, IDC_ARROW, KillTimer, LoadCursorW, MSG, RegisterClassExW,
    SetTimer, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_ERASEBKGND,
    WM_GETOBJECT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SIZE, WM_TIMER, WM_USER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_VISIBLE,
    WindowFromPoint,
};
use windows::core::w;

mod accessible;
pub(crate) mod drag;
mod event_handler;
mod layout;
mod new_tab_button;
mod renderer;
mod scroll;
mod spinner;
mod state;

pub use state::TabDropTarget;
use state::{TabItem, TabState};

/// ウィンドウクラス名。登録・生成・[`accessible`] のクラス照合の単一の定義元。
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerTabBar");

/// 読み込み中スピナー（#679）を回す `SetTimer` の ID。
const SPINNER_TIMER_ID: usize = 1;

/// ドラッグ中に帯の端で送り続ける（#1257）`SetTimer` の ID。
const DRAG_SCROLL_TIMER_ID: usize = 2;

/// タブ本体 / + / シェブロンの hover フェード（#682）を進める `SetTimer` の ID。
const HOVER_FADE_TIMER_ID: usize = 3;

/// × ボタンの hover フェード（#682）を進める `SetTimer` の ID。
///
/// タブ本体と分けるのは、× がタブの内側にあり**同時に hover する**ため
/// （[`TabState::close_hover`](state::TabState::close_hover)）。
const CLOSE_FADE_TIMER_ID: usize = 4;

/// ファイルドラッグの滞留でタブを自動切替する（#1498）`SetTimer` の ID。
const DRAG_SWITCH_TIMER_ID: usize = 5;

// ---- ファイルドラッグ中に帯を駆動する private メッセージ（#1498 / #1730）----
//
// 登録した [`IDropTarget`](crate::presentation::itemviews::external_drop_target) が
// `DragOver` / `DragLeave` を翻訳してこのバーへ送る。COM 側は「ファイルドラッグか」を見て座標を
// 渡すだけで、当たり判定もタイマーも帯が持つ——一覧が外部 D&D（#588）を `ILVM_DRAG_OVER` へ
// 合流させているのと同じ作りで、**外から Send して実機検証できる**入口にもなる
// （OLE ドラッグ自体は合成できない）。
//
// 接頭辞が `TCM_` でないのは、それが `SysTabControl32` の標準メッセージ（`TCM_FIRST = 0x1300`）の
// 名前空間だから。この帯はまさにそれを使わない自前実装なので、同じ綴りにすると読み手が標準
// メッセージと取り違える。`NFTB` は `NextFilerTabBar`（ウィンドウクラス名）から。
/// ファイルドラッグが帯の上を通過中。`lparam` は帯のクライアント座標（`MAKELPARAM(x, y)`）。
///
/// 戻り値は `lparam` の下のタブ（#1730 の直接ドロップの宛先）を [`encode_drag_hit`] で
/// 符号化したもの。**当たり判定を帯の外へ出さない**ための戻り値で、COM 側はこれを
/// [`drop_destination_at`] 経由でしか読まない。
pub(crate) const NFTB_DRAG_OVER: u32 = WM_USER + 0x100;
/// ファイルドラッグが帯から外れた / 終わった。滞留と hover を畳む。
pub(crate) const NFTB_DRAG_LEAVE: u32 = WM_USER + 0x101;

// ---- タブのペイン間ドラッグ（#1417）でバー同士がやり取りする private メッセージ ----
//
// 掴んだ側の帯がキャプチャを持ったまま、ポインタの下にある**反対ペインの帯**へ直接 Send する。
// 相手の当たり判定（+ ボタンか、どのスロットか）は相手の帯が持つ——ファイルドラッグの
// [`NFTB_DRAG_OVER`] と同じ分け方で、掴んだ側は相手の矩形も並びも知らない。親（メイン
// ウィンドウ）を経由しないのは、ドラッグ中の目印は帯同士の見た目の話で `WindowState` を
// 触る理由が無いため。確定（落とした）ときだけ親へ `AppMessage::TabDroppedOnPane` を送る。

/// 反対ペインから掴まれたタブが帯の上を通過中。`lparam` は**受け側の**クライアント座標。
///
/// 戻り値は落とし先を [`encode_cross_drop`] で符号化したもの。受け側は目印（挿入位置の縦線 /
/// + ボタンの hover）を出す。
pub(crate) const NFTB_TAB_DRAG_OVER: u32 = WM_USER + 0x102;
/// 反対ペインから掴まれたタブが帯から外れた / ドラッグが終わった。目印を畳む。
pub(crate) const NFTB_TAB_DRAG_LEAVE: u32 = WM_USER + 0x103;

/// [`NFTB_TAB_DRAG_OVER`] の戻り値の符号化。`0` は「落とせない」、`1` は + ボタン、
/// スロット `i` は `i + 2`。[`encode_drag_hit`] と同じく `LRESULT(0)`（処理しなかった）を
/// 有効な答えに使わない。
fn encode_cross_drop(target: Option<TabDropTarget>) -> isize {
    match target {
        None => 0,
        Some(TabDropTarget::NewTab) => 1,
        Some(TabDropTarget::Slot(i)) => i as isize + 2,
    }
}

/// [`encode_cross_drop`] の逆。
fn decode_cross_drop(value: isize) -> Option<TabDropTarget> {
    match value {
        v if v <= 0 => None,
        1 => Some(TabDropTarget::NewTab),
        v => Some(TabDropTarget::Slot(v as usize - 2)),
    }
}

/// スクリーン座標 `screen_pt` の下にある、`own` と**同じ親を持つ別の**タブバー（#1417）。
///
/// クラス名だけで判定すると、別プロセスの NextFiler（`new-window`）の帯まで拾う——
/// そちらのペインへは `AppMessage` が届かない。親の一致で同じウィンドウの反対ペインに絞る。
pub(crate) fn other_tab_bar_at(own: HWND, screen_pt: POINT) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::GetParent;
    let under = unsafe { WindowFromPoint(screen_pt) };
    if under.0.is_null()
        || under == own
        || !crate::presentation::accessibility::bar::is_class(under, CLASS_NAME)
    {
        return None;
    }
    let parent_of = |hwnd| unsafe { GetParent(hwnd) }.ok();
    (parent_of(under).is_some() && parent_of(under) == parent_of(own)).then_some(under)
}

/// 反対ペインの帯 `bar` に、スクリーン座標 `screen_pt` へ落としたときの行き先を尋ねる
/// （[`NFTB_TAB_DRAG_OVER`]）。副作用として `bar` は目印を出す。
pub(crate) fn query_cross_drop(bar: HWND, screen_pt: POINT) -> Option<TabDropTarget> {
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let mut pt = screen_pt;
    unsafe {
        let _ = ScreenToClient(bar, &mut pt);
    }
    let packed = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
    let answer = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            bar,
            NFTB_TAB_DRAG_OVER,
            Some(WPARAM(0)),
            Some(LPARAM(packed as i32 as isize)),
        )
    };
    decode_cross_drop(answer.0)
}

/// 反対ペインの帯 `bar` の目印を畳ませる（[`NFTB_TAB_DRAG_LEAVE`]）。
pub(crate) fn send_cross_leave(bar: HWND) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(bar, NFTB_TAB_DRAG_LEAVE, None, None);
    }
}

/// [`NFTB_DRAG_OVER`] の戻り値の符号化（#1730）。`None`＝タブではない（+ ボタン・シェブロン・
/// 窓の外）を `0`、タブ `i` を `i + 1` で表す。`LRESULT(0)` は「処理しなかった」とも読める値
/// なので、**タブ 0 を 0 で返さない**のが要点。
fn encode_drag_hit(hit: Option<usize>) -> isize {
    hit.map_or(0, |i| i as isize + 1)
}

/// [`encode_drag_hit`] の逆。
fn decode_drag_hit(value: isize) -> Option<usize> {
    (value > 0).then(|| value as usize - 1)
}

/// ファイルドラッグの当たり判定を帯へ問い合わせ、ドロップの宛先を得る（#1730）。
///
/// **当たり判定は帯（`tab_at`）が持つ**という #1498 の分け方をそのまま使う——COM 側は
/// タブの矩形も並び順も知らないまま、点を渡して答えだけを受け取る。副作用として滞留の計測と
/// hover も進むが、これは `DragOver` のたびに帯へ伝えるべきものなので 1 通で足りる。
pub(crate) fn drop_destination_at(
    bar: HWND,
    pt: POINT,
) -> Option<crate::presentation::components::specs::DropDestination> {
    let packed = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
    let hit = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            bar,
            NFTB_DRAG_OVER,
            Some(WPARAM(0)),
            Some(LPARAM(packed as i32 as isize)),
        )
    };
    let tab_index = decode_drag_hit(hit.0)?;
    Some(
        crate::presentation::components::specs::DropDestination::Tab {
            pane_index: event_handler::pane_index_of(bar),
            tab_index,
        },
    )
}

/// ファイルドラッグが帯から外れた / 終わったことを伝える（[`NFTB_DRAG_LEAVE`]）。
pub(crate) fn send_drag_leave(bar: HWND) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(bar, NFTB_DRAG_LEAVE, None, None);
    }
}

/// `WM_MOUSEWHEEL` の宛先が「カーソル下のタブバー」になるよう振り替える（#1257）。
///
/// **メッセージループ（`MainWindow::run`）から毎メッセージ呼ぶ。** ホイールはフォーカスを持つ
/// 窓へ届く仕様だが、タブバーは `set_focus` を呼ばれる経路が無く**フォーカスを持たない**ので、
/// バー側で `WM_MOUSEWHEEL` を処理しても永久に届かない。
///
/// 振り替えるのはカーソル下がタブバーのときだけ。全コントロールをホバー優先にすると、
/// 編集欄やコンボまで含めた既存の経路の意味が変わる（それは別の判断）。
pub(crate) fn retarget_wheel(message: &mut MSG) {
    if message.message != WM_MOUSEWHEEL {
        return;
    }
    // ホイールの座標はスクリーン座標。
    let pt = POINT {
        x: (message.lParam.0 & 0xFFFF) as i16 as i32,
        y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let under_cursor = unsafe { WindowFromPoint(pt) };
    if crate::presentation::accessibility::bar::is_class(under_cursor, CLASS_NAME) {
        message.hwnd = under_cursor;
    }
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

            let mut state = Box::<TabState>::default();

            // 状態への生ポインタを GWLP_USERDATA に格納
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut TabState as isize,
            );

            Self::apply_accessible_name_to(handle);

            // ファイルドラッグの滞留（#1498）とタブへの直接ドロップ（#1730）を受けるため
            // `IDropTarget` を登録する。一覧・ツリーとまったく同じ COM 実装に**帯という面**を
            // 渡すだけで、右ドラッグメニュー・仮想ドラッグ（#597）・move の二重削除抑止といった
            // 門番隣接の規約を書き足さずに共有する。`RegisterDragDrop` が AddRef で COM
            // オブジェクトを保持するためローカルの `target` は drop してよく、解放は `Drop` の
            // `RevokeDragDrop`。OleInitialize 済みの UI スレッドで生成される前提（#588 と同じ）。
            let target: windows::Win32::System::Ole::IDropTarget =
                crate::presentation::itemviews::external_drop_target::ExternalDropTarget::for_tab_bar(
                    handle,
                )
                .into();
            if let Err(e) = windows::Win32::System::Ole::RegisterDragDrop(handle, &target) {
                log::warn!("RegisterDragDrop failed for tab bar: {:?}", e);
            }

            Ok(Self { handle, state })
        }
    }

    /// 支援技術向けの名前（#802）を帯へ載せる。個々のタブは自前描画で子ウィンドウを持たない
    /// ため、タブ単位の公開は後続 Issue。
    ///
    /// **生成時とロケール切替（#1667）の両方がここを通る。**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-tab-bar"),
        );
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
                // ファイルドラッグの滞留（#1498）。座標は帯のクライアント座標。
                // 戻り値は `pt` の下のタブ（#1730）。
                NFTB_DRAG_OVER => {
                    let pt = event_handler::lparam_to_point(lparam);
                    let hit = event_handler::on_drag_over(&mut *state_ptr, window, pt);
                    LRESULT(encode_drag_hit(hit))
                }
                NFTB_DRAG_LEAVE => {
                    event_handler::on_drag_leave(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // 反対ペインから掴まれたタブの通過（#1417）。座標はこの帯のクライアント座標。
                NFTB_TAB_DRAG_OVER => {
                    let pt = event_handler::lparam_to_point(lparam);
                    let target = event_handler::on_cross_drag_over(&mut *state_ptr, window, pt);
                    LRESULT(encode_cross_drop(target))
                }
                NFTB_TAB_DRAG_LEAVE => {
                    event_handler::on_cross_drag_leave(&mut *state_ptr, window);
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                // キャプチャを奪われたらドラッグ並べ替えを中止する（#901）。
                WM_CAPTURECHANGED => event_handler::handle_capture_changed(&mut *state_ptr, window),
                WM_MBUTTONUP => event_handler::handle_mbutton_up(&*state_ptr, window, lparam),
                // 帯の横スクロール（#1257）。ここへ届くのは `retarget_wheel` が宛先を
                // 振り替えた場合だけ（このバーはフォーカスを持たない）。
                WM_MOUSEWHEEL => event_handler::handle_mouse_wheel(&mut *state_ptr, window, wparam),
                // 帯の幅はタブの圧縮量（#1255）と + ボタン（#679）の位置に効くので、
                // 幅を控えるだけでなく配置も作り直す。クラスに `CS_HREDRAW` があるので
                // 再描画は OS 側が起こす。
                WM_SIZE => {
                    let state = &mut *state_ptr;
                    state.client_width = (lparam.0 & 0xFFFF) as i16 as i32;
                    layout::recompute(state, window);
                    DefWindowProcW(window, message, wparam, lparam)
                }
                // ドラッグ中の端送り（#1257）。ポインタが止まっていても進む。
                WM_TIMER if wparam.0 == DRAG_SCROLL_TIMER_ID => {
                    event_handler::on_drag_scroll_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // ファイルドラッグの滞留でタブを切り替える（#1498）。**借用を手放してから送る**
                // ——親はこの同期通知の中でこのバーの選択を書き換える。
                WM_TIMER if wparam.0 == DRAG_SWITCH_TIMER_ID => {
                    let message = event_handler::take_drag_switch_message(&mut *state_ptr, window);
                    if let Some(message) = message {
                        event_handler::send_to_parent(window, message);
                    }
                    LRESULT(0)
                }
                // hover のフェードのコマ送り（#682）。
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == CLOSE_FADE_TIMER_ID => {
                    event_handler::on_close_fade_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // スピナーのコマ送り（#679）。
                WM_TIMER if wparam.0 == SPINNER_TIMER_ID => {
                    let state = &mut *state_ptr;
                    state.spinner_phase = state.spinner_phase.wrapping_add(1);
                    let _ =
                        windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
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
    ///
    /// ファイルドラッグの滞留先（#1498）も同じ理由で捨てる——こちらは 700ms 後に**その index の
    /// タブへ切り替える**ので、持ち越すと並びが変わった先の別のタブが表に出る。次の
    /// `NFTB_DRAG_OVER` で滞留を数え直させる。
    fn forget_press(&mut self) {
        // 反対ペインへ運んでいる途中なら、相手の目印も畳ませる（#1417）。
        event_handler::abandon_cross_drag(&mut self.state);
        self.state.drag = None;
        self.state.pressed_tab_index = None;
        self.state.press_origin = None;
        // 掴んだ状態を捨てたら端送り（#1257）も止める。残すと帯だけが動き続ける。
        event_handler::sync_drag_scroll_timer(&mut self.state, self.handle);
        event_handler::forget_drag_hover(&mut self.state, self.handle);
    }

    fn update_layout(&mut self) {
        layout::recompute(&mut self.state, self.handle);
        self.invalidate();
    }

    /// 表示順 `index` のタブが窓の中へ入るまで帯を送る（#1257）。
    ///
    /// **選択が変わる経路から呼ぶ。** 配置を作り直す
    /// [`layout::recompute`](layout::recompute) では呼ばない — 背景の列挙がキャプションを
    /// 書き換えるたびに、手で送った位置が巻き戻ってしまう。
    fn scroll_into_view(&mut self, index: usize) {
        let delta = scroll::into_view_delta(&self.state.layouts, &self.state.geometry, index);
        let target = self.state.scroll_x + delta;
        if scroll::set_scroll(&mut self.state, target) {
            self.invalidate();
        }
    }

    /// 読み込み中のタブの有無へタイマーを合わせる（#679）。**`loading` を変えうる操作の後で必ず呼ぶ。**
    ///
    /// アニメーションを切っている環境（`SPI_GETCLIENTAREAANIMATION` が false）ではタイマーを
    /// 張らない。スピナーはコマ 0 のまま静止して描かれ、「読み込み中である」ことは伝わる。
    fn sync_spinner_timer(&mut self) {
        // HWND を持たないダミー（単体テスト）は状態だけ持ち、OS のタイマーには触らない。
        if self.handle.0.is_null() {
            return;
        }
        let want =
            self.state.items.iter().any(|i| i.loading) && spinner::client_area_animation_enabled();
        if want == self.state.spinner_timer {
            return;
        }
        unsafe {
            if want {
                SetTimer(
                    Some(self.handle),
                    SPINNER_TIMER_ID,
                    crate::presentation::constants::layout::TAB_SPINNER_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.handle), SPINNER_TIMER_ID);
                // 次に読み込みが始まったら真上から回り始める。
                self.state.spinner_phase = 0;
            }
        }
        self.state.spinner_timer = want;
    }
}

impl TabControlOperation for TabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
        // タブの名前に入る色名（#1437）も言語で変わる。版数を進めてその場で差分を通知する
        // ——フォルダーのタブは言語切替でキャプションが書き換わらず、帯にメッセージが届く
        // 保証も無いので、次のメッセージ後の通知を待たない。
        let epoch = &self.state.locale_epoch;
        epoch.set(epoch.get().wrapping_add(1));
        accessible::notify_changes(self.handle);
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
                // 列挙はタブを作ったあとに投入される。立てるのは `set_tab_loading` の仕事。
                loading: false,
                // 新規タブは常に未ロック。復元・複製で既存のロックを持ち込む経路は
                // `set_tab_locked` を後から呼ぶ（`Pane::sync_tab_locks` 参照）。
                locked: false,
                // 新規タブは常に無色。色を持ち込む経路は `set_tab_color` を後から呼ぶ
                // （`Pane::sync_tabs` / `Pane::add_tab_at` 参照）。
                color: None,
            },
        );
        if let Some(sel) = self.state.selected_index
            && insert_at <= sel
        {
            self.state.selected_index = Some(sel + 1);
        }
        // 右クリックメニューの対象も同じだけずらす（#1734）。選択と同じく表示 index で
        // 持っているので、追随させないと目印が別のタブへ移る。
        if let Some(target) = self.state.menu_target
            && insert_at <= target
        {
            self.state.menu_target = Some(target + 1);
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
        // 右クリックメニューの対象も追随させる（#1734、PR #1998 レビュー P2）。**対象自身が
        // 消えたら目印ごと落とす**——選択のように隣へ寄せてはならない。コマンド側は押したタブを
        // `view_id` で引き直して「消えていたら何もしない」ので、隣へ寄せると*何も起きない操作の
        // 対象として無関係なタブが光る*。
        //
        // 追随が要るのは #1991 の自動クローズが**メニューを開いている間に**タブを減らすため
        // （監視イベントと存在確認の非同期な結果が起点で、ポップアップのモーダルループが
        // それを配送する）。目印だけ動かないと、破壊的な項目の唯一の対象表示と実際の対象が
        // 食い違う。
        self.state.menu_target = match self.state.menu_target {
            Some(target) if target == index => None,
            Some(target) if target > index => Some(target - 1),
            other => other,
        };
        self.forget_press();
        // 読み込み中のタブごと閉じられたら、最後の 1 枚だったときにタイマーを落とす（#679）。
        self.sync_spinner_timer();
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
        // 対象も同一性で追随させる（#1734）。並べ替えは利用者の入力が起点なのでメニューを
        // 開いている間には起きないが、追随の規則を選択と揃えておく——ここだけ据え置くと、
        // 将来「入力を伴わない並べ替え」が入ったときに目印だけが取り残される。
        self.state.menu_target = self
            .state
            .menu_target
            .map(|target| drag::follow_index(target, from, to));
        // 並べ替えでタブの位置が変わるので、押下もホバーも引き直させる。hover のキーは
        // 表示順 index なので、フェード（#682）も残すと**別のタブ**が光りながら消える。
        self.forget_press();
        self.state.hover.clear();
        self.state.close_hover.clear();
        self.update_layout();
        // 動かしたタブは見えるところへ（#1257）。端まで運んで落としたタブが、離した途端に
        // 窓の外へ消えては何が起きたか分からない。
        self.scroll_into_view(to);
    }

    fn set_item_text(&mut self, index: usize, text: &str) {
        if let Some(item) = self.state.items.get_mut(index) {
            item.caption = text.to_owned();
            self.update_layout();
        }
    }

    fn caption(&self, index: usize) -> Option<String> {
        self.state.items.get(index).map(|i| i.caption.clone())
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

    fn set_tab_loading(&mut self, tab_index: usize, loading: bool) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.loading == loading {
            return;
        }
        item.loading = loading;
        self.sync_spinner_timer();
        // 幅は変わらない（スピナーはアイコンと同じ矩形を使う）ので再配置は要らない。
        self.invalidate();
    }

    fn set_tab_locked(&mut self, tab_index: usize, locked: bool) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.locked == locked {
            return;
        }
        item.locked = locked;
        // 幅は変わらない（× の絵が錠に替わるだけ）ので再配置は要らないが、再描画は要る
        // （#1395 M2: × の位置に錠を描き、× の当たり判定もロック中は立てない）。
        self.invalidate();
    }

    fn set_tab_color(&mut self, tab_index: usize, color: Option<crate::domain::tag::TagColor>) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.color == color {
            return;
        }
        item.color = color;
        // 幅は変わらない（帯を敷くだけ）ので再配置は要らないが、再描画は要る（#1437）。
        self.invalidate();
    }

    fn refresh_animation_setting(&mut self) {
        let spinning = self.state.items.iter().any(|i| i.loading);
        self.sync_spinner_timer();
        // 止めた側はコマ 0 の静止画へ描き直す必要がある（`sync_spinner_timer` がコマ番号を
        // 戻すだけで、次の再描画は起こさないため）。回っていなければ見た目は変わらない。
        if spinning {
            self.invalidate();
        }
    }

    fn get_current_sel(&self) -> Option<usize> {
        self.state.selected_index
    }

    fn set_current_sel(&mut self, index: usize) {
        if index < self.state.items.len() {
            // 送る（#1257）のは選択が**変わった**ときだけ。同じ index の押し直しでも送ると、
            // `update_active_tab_text` がキャプション更新のたびにこれを呼ぶため、手で送った
            // 位置が背景の列挙完了で巻き戻る。
            let changed = self.state.selected_index != Some(index);
            self.state.selected_index = Some(index);
            if changed {
                // キーボード（`Ctrl+Tab` 等）で選ばれたタブが窓の外なら送る。
                self.scroll_into_view(index);
            }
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
        // 判定はバー内部のポインタ経路と同じ関門を通す（#1257）。ここを素の矩形走査にすると、
        // 窓の外で見えていないタブがコンテキストメニューの「閉じる」の対象になる。
        event_handler::tab_at(&self.state, pt)
    }

    fn set_menu_target(&mut self, index: Option<usize>) {
        if self.state.menu_target == index {
            return;
        }
        self.state.menu_target = index;
        // **同期で塗り直す。** 直後にポップアップがモーダルループへ入るので、`InvalidateRect`
        // だけだと目印が出るのはメニューが開いたあと（＝重なった後）になりうる。ここで走る
        // `WM_PAINT` は帯自身の `TabState` しか触らないため、`WindowState` の借用とは無関係。
        self.invalidate();
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(self.handle);
        }
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        // GWLP_USERDATA をクリアして、ウィンドウが破棄後に dangling pointer が参照されないようにする
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
        }
        // スピナーのタイマーを落とす（#679）。`DestroyWindow` でも解放されるが、
        // `GWLP_USERDATA` を消したあとの `WM_TIMER` は state を引けず素通りになるので、
        // 明示的に止めて対称にしておく。
        if self.state.spinner_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), SPINNER_TIMER_ID);
            }
            self.state.spinner_timer = false;
        }
        // hover のフェード（#682）のタイマーも落とす。
        self.state.hover.stop(self.handle);
        self.state.close_hover.stop(self.handle);
        // ドラッグ中の端送り（#1257）も同様に対称へ畳む。
        if self.state.drag_scroll_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), DRAG_SCROLL_TIMER_ID);
            }
            self.state.drag_scroll_timer = false;
        }
        // ファイルドラッグの自動切替（#1498）のタイマーと `IDropTarget` 登録も対称に外す。
        if self.state.drag_switch_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), DRAG_SWITCH_TIMER_ID);
            }
            self.state.drag_switch_timer = false;
        }
        unsafe {
            let _ = windows::Win32::System::Ole::RevokeDragDrop(self.handle);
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
    use state::TabHoverTarget;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::System::SystemServices::MK_LBUTTON;

    /// ここでのテストが前提にする「余裕のある帯」の幅。タブ数枚が自然幅のまま収まる。
    const ROOMY_BAR: i32 = 800;

    /// HWND を必要としないダミーの TabControl を組み立てるヘルパー。
    ///
    /// 帯の幅は**余裕のある値**を入れる。実機の初期値（`TabState::default` ＝ 生成時の
    /// プレースホルダー幅）のままだと、タブ幅圧縮（#1255）が常に下限まで効いてしまい、
    /// 幅に関係しないテストまで最小幅のタブを見ることになる。帯の狭さそのものを見る
    /// テストは `state.client_width` を置き換えてから並べ直す。
    fn make_tab_control() -> TabControl {
        let mut state = Box::<TabState>::default();
        state.client_width = ROOMY_BAR;
        TabControl {
            handle: HWND(std::ptr::null_mut()),
            state,
        }
    }

    /// `caption` は帯が今表示している見出しを返し、`set_item_text` で更新され、範囲外は `None`。
    ///
    /// **落ちる条件**: 挿入時の文字列を保持し続ける実装、範囲外で panic する実装。
    #[test]
    fn caption_returns_the_current_heading() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "first", None);
        tc.insert_tab(1, "second", None);
        assert_eq!(tc.caption(1).as_deref(), Some("second"));

        tc.set_item_text(1, "renamed");

        assert_eq!(tc.caption(1).as_deref(), Some("renamed"));
        assert_eq!(tc.caption(0).as_deref(), Some("first"));
        assert_eq!(tc.caption(2), None);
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

    /// 右クリックメニューの対象タブは、**ポインタが載っていなくても** hover の見た目で
    /// 描かれる（#1734）。
    ///
    /// ポップアップがキャプチャを取ると帯には `WM_MOUSELEAVE` が届いて hover が消えるので、
    /// これが無いと「他 / 左 / 右を閉じる」を選ぶ瞬間に基準タブの目印が 1 つも無くなる。
    /// **hover が 0 の状態で測る**のが要点——hover が載ったままの足場では、目印を消しても
    /// 同じ値が返って緑になる。
    #[test]
    fn the_context_menu_target_is_drawn_as_hovered() {
        use super::renderer::tab_hover_alpha;

        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);

        assert_eq!(
            tab_hover_alpha(&tc.state, 1),
            0.0,
            "前提: hover は載っていない"
        );

        tc.set_menu_target(Some(1));
        assert_eq!(
            tab_hover_alpha(&tc.state, 1),
            1.0,
            "対象タブは hover 相当で描く"
        );
        assert_eq!(
            tab_hover_alpha(&tc.state, 0),
            0.0,
            "対象でないタブは変わらない"
        );

        // 閉じたら倒す。倒し忘れると目印が居座る（`show_tab_context_menu` の `act` が
        // 選ばれなくても呼ぶ前提で、ここは状態側の受け口だけを確かめる）。
        tc.set_menu_target(None);
        assert_eq!(tab_hover_alpha(&tc.state, 1), 0.0);
    }

    /// **メニューの対象の目印はタブの増減へ追随する**（#1734、PR #1998 レビュー P2）。
    ///
    /// 目印は選択と同じく表示 index で持っている。#1991 の自動クローズは**メニューを開いて
    /// いる間に**タブを減らす（監視イベントと存在確認の非同期な結果が起点で、ポップアップの
    /// モーダルループがそれを配送する）ので、据え置くと目印が別のタブへ移り、破壊的な項目の
    /// 唯一の対象表示と実際の対象が食い違う。
    ///
    /// **対象自身が消えたときだけは隣へ寄せずに落とす。** コマンド側は押したタブを `view_id`
    /// で引き直して「消えていたら何もしない」ので、寄せると*何も起きない操作の対象として
    /// 無関係なタブが光る*。
    #[test]
    fn the_context_menu_target_follows_tab_changes() {
        use super::renderer::tab_hover_alpha;

        let mut tc = make_tab_control();
        for name in ["A", "B", "C", "D"] {
            let at = tc.state.items.len();
            tc.insert_tab(at, name, None);
        }

        // C（index 2）を押した状態で、手前の A が自動クローズされた。
        tc.set_menu_target(Some(2));
        tc.delete_tab(0);
        assert_eq!(tc.state.menu_target, Some(1), "繰り上がって同じタブを指す");
        assert_eq!(tab_hover_alpha(&tc.state, 1), 1.0, "光るのは C");
        assert_eq!(
            tab_hover_alpha(&tc.state, 2),
            0.0,
            "据え置くとここ（D）が光り、実際の対象と食い違う"
        );

        // 後ろのタブが消えても対象は動かない。
        tc.delete_tab(2);
        assert_eq!(tc.state.menu_target, Some(1));

        // 手前に増えた分もずれる。
        tc.insert_tab(0, "Z", None);
        assert_eq!(tc.state.menu_target, Some(2));

        // 並べ替えは選択と同じ規則で追随する。
        tc.move_tab(2, 0);
        assert_eq!(tc.state.menu_target, Some(0));

        // **対象自身が消えたら落とす**（隣へ寄せない）。
        tc.delete_tab(0);
        assert_eq!(tc.state.menu_target, None);
        assert_eq!(tab_hover_alpha(&tc.state, 0), 0.0);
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

    /// hover を直接組み立てる（#682）。ダミーの `HWND` ではフェードが即座に終端へ落ちるので、
    /// これだけで「hover し切った状態」になる。
    fn set_hover(tc: &mut TabControl, target: Option<TabHoverTarget>, close: Option<usize>) {
        let hc = tc.state.colors.high_contrast;
        tc.state.hover.set_target(tc.handle, target, hc);
        tc.state.close_hover.set_target(tc.handle, close, hc);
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
            pointer_x: 65,
            cross: None,
            split: false,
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
                pointer_x: 65,
                cross: None,
                split: false,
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
        set_hover(&mut tc, Some(TabHoverTarget::Tab(0)), Some(0));
        tc.state.pressed_tab_index = Some(0);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 200,
            pointer_x: 205,
            cross: None,
            split: false,
        });

        tc.move_tab(0, 2);

        assert_eq!(tc.state.hover.target(), None);
        assert_eq!(tc.state.close_hover.target(), None);
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(tc.state.press_origin.is_none());
        assert!(tc.state.drag.is_none());
    }

    /// ファイルドラッグの滞留先（#1498）も表示順の index なので、タブの増減・並べ替えで捨てる。
    ///
    /// 持ち越すと 700ms 後に**その index のタブ**へ切り替わる——並びが変わっていれば、
    /// カーソルの下に無い別のタブが表に出る。押下（#901）と違って離すまで待つ必要が無く、
    /// 背景のジョブがタブを 1 枚閉じただけでも起きる。
    #[test]
    fn tab_list_changes_forget_the_pending_drag_switch() {
        for change in ["insert", "delete", "move"] {
            let mut tc = tab_control_with_abc();
            tc.state.drag_hover_tab = Some(2);
            tc.state.drag_switch_timer = true;

            match change {
                "insert" => tc.insert_tab(0, "D", None),
                "delete" => tc.delete_tab(0),
                _ => tc.move_tab(0, 2),
            }

            assert_eq!(tc.state.drag_hover_tab, None, "{change} で滞留先が残った");
            assert!(!tc.state.drag_switch_timer, "{change} でタイマーが残った");
        }
    }

    /// クライアント座標を `WM_LBUTTONDOWN` などの `LPARAM` へ詰める。
    fn lparam_of(pt: POINT) -> LPARAM {
        LPARAM(((pt.y as isize) << 16) | (pt.x as isize & 0xFFFF))
    }

    fn center(rect: RECT) -> POINT {
        POINT {
            x: (rect.left + rect.right) / 2,
            y: (rect.top + rect.bottom) / 2,
        }
    }

    /// タブ 3 枚を余裕のある幅の帯へ並べたバー（圧縮は効かない）。
    fn wide_bar_with_abc() -> TabControl {
        tab_control_with_abc()
    }

    /// 最小幅まで詰めても収まらない枚数を狭い帯へ並べたバー（#1255 の圧縮が下限で止まる状態）。
    ///
    /// この枚数では横スクロール（#1257）へ切り替わり、シェブロンが出る。
    fn overflowing_bar() -> TabControl {
        let mut tc = make_tab_control();
        tc.state.client_width = 200;
        for i in 0..8 {
            tc.insert_tab(i, "T", None);
        }
        assert!(
            tc.state.geometry.overflow && tc.state.geometry.max_scroll > 0,
            "この幅・枚数ではタブ列が窓を超える前提のヘルパー"
        );
        tc
    }

    fn scroll_button_center(tc: &TabControl, dir: scroll::ScrollDir) -> POINT {
        center(scroll::button_rect(
            dir,
            tc.state.client_width,
            tc.state.dpi,
        ))
    }

    /// `WM_MOUSEWHEEL` の `WPARAM`（上位ワードが回転量）。
    fn wheel_wparam(delta: i32) -> WPARAM {
        WPARAM((delta as i16 as u16 as usize) << 16)
    }

    /// タブ全体が窓の中に収まっているか。
    fn fully_visible(tc: &TabControl, index: usize) -> bool {
        let r = tc.state.layouts[index].tab_rect;
        r.left >= tc.state.geometry.viewport_left && r.right <= tc.state.geometry.viewport_right
    }

    /// ▶ を 1 回押す。
    fn click_chevron(tc: &mut TabControl, dir: scroll::ScrollDir) {
        let pt = lparam_of(scroll_button_center(tc, dir));
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, pt);
            event_handler::handle_lbutton_up(&mut tc.state, tc.handle, pt);
        }
    }

    fn new_tab_rect(tc: &TabControl) -> RECT {
        new_tab_button::rect_for(
            &tc.state.layouts,
            &tc.state.geometry,
            tc.state.client_width,
            tc.state.dpi,
        )
    }

    /// 「+」ボタン（#679）は末尾タブの右に出て、タブとは重ならない。
    #[test]
    fn the_new_tab_button_sits_after_the_last_tab() {
        let tc = wide_bar_with_abc();
        let plus = new_tab_rect(&tc);
        assert!(
            plus.left >= tc.state.layouts[2].tab_rect.right,
            "末尾タブの右"
        );
        assert!(plus.right <= tc.state.client_width, "帯の内側");
        // ボタンの上はどのタブでもない。
        assert_eq!(tc.hit_test(center(plus)), None);
    }

    /// 「+」の押下はタブを掴まない（#679）。掴むと、そのままドラッグ並べ替え（#901）が始まる。
    #[test]
    fn pressing_the_new_tab_button_never_grabs_a_tab() {
        let mut tc = wide_bar_with_abc();
        let plus = center(new_tab_rect(&tc));

        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(plus));
        }

        assert!(tc.state.pressed_new_tab, "+ の押下として記録される");
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(
            tc.state.press_origin.is_none(),
            "開始点が残るとしきい値を超えた時点でドラッグが始まる"
        );
        assert!(tc.state.drag.is_none());
    }

    /// 溢れていても + とシェブロンの下にタブは来ない（#1257）。
    ///
    /// #679 の頃はタブ列が帯いっぱいまで伸びて + へ重なり、「重なりでは + を優先する」規則で
    /// 凌いでいた。横スクロールでは付属物のぶんを窓から外して確保するので、そもそも重ならない。
    #[test]
    fn the_bar_furniture_never_has_a_tab_underneath() {
        let mut tc = overflowing_bar();
        let plus = center(new_tab_rect(&tc));
        let back = center(scroll::button_rect(
            scroll::ScrollDir::Left,
            tc.state.client_width,
            tc.state.dpi,
        ));
        let forward = center(scroll::button_rect(
            scroll::ScrollDir::Right,
            tc.state.client_width,
            tc.state.dpi,
        ));

        for (name, pt) in [("+", plus), ("◀", back), ("▶", forward)] {
            assert_eq!(tc.hit_test(pt), None, "{name} の下でタブが当たった");
            assert_eq!(
                event_handler::close_target(&tc.state, pt),
                None,
                "{name} の中クリックでタブが閉じる"
            );
        }

        // 押下でもタブを掴まない（掴むとそのままドラッグ並べ替えが始まる, #901）。
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(plus));
        }
        assert!(tc.state.pressed_new_tab);
        assert_eq!(tc.state.pressed_tab_index, None);

        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(forward));
        }
        assert_eq!(tc.state.pressed_scroll, Some(scroll::ScrollDir::Right));
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(!tc.state.pressed_new_tab);
    }

    /// 窓の外へ出たタブは掴めないし閉じられない（#1257）。
    ///
    /// 配置は窓の外まで続いているので、矩形だけで判定すると**見えていないタブ**が
    /// 中クリックで閉じる。判定は `tab_at` 1 か所へ寄せてある。
    #[test]
    fn tabs_outside_the_viewport_cannot_be_clicked() {
        let mut tc = overflowing_bar();
        // 末尾まで送る ＝ 先頭タブが窓の左外へ出る。
        let max = tc.state.geometry.max_scroll;
        assert!(max > 0, "この幅・枚数では送れる前提のテスト");
        assert!(scroll::set_scroll(&mut tc.state, max));

        let first = tc.state.layouts[0].tab_rect;
        assert!(
            first.right <= tc.state.geometry.viewport_left,
            "窓の外に出た"
        );
        assert_eq!(tc.hit_test(center(first)), None);
        assert_eq!(event_handler::close_target(&tc.state, center(first)), None);

        // 窓の中に居るタブは従来どおり当たる。
        let last = tc.state.layouts.last().unwrap().tab_rect;
        assert_eq!(tc.hit_test(center(last)), Some(tc.state.items.len() - 1));
    }

    /// 最小幅でも収まらない枚数でも、**マウスだけでどのタブも選べて閉じられる**（受け入れ条件, #1257）。
    ///
    /// 送った先で当たり判定と×が付いてくることまで見る。矩形が動くだけで判定が追随しなければ、
    /// 「見えているのに押せないタブ」が残る。
    #[test]
    fn every_tab_becomes_reachable_by_scrolling() {
        let mut tc = overflowing_bar();
        let count = tc.state.items.len();
        assert!(
            (0..count).any(|i| !fully_visible(&tc, i)),
            "最初から全部見えているなら到達手段を検証できない"
        );

        let mut selectable = vec![false; count];
        let mut closable = vec![false; count];
        loop {
            for i in 0..count {
                if !fully_visible(&tc, i) {
                    continue;
                }
                let tab = center(tc.state.layouts[i].tab_rect);
                let close = center(tc.state.layouts[i].close_btn_rect);
                selectable[i] |= tc.hit_test(tab) == Some(i);
                closable[i] |= event_handler::close_target(&tc.state, close) == Some(i);
            }
            let before = tc.state.scroll_x;
            click_chevron(&mut tc, scroll::ScrollDir::Right);
            if tc.state.scroll_x == before {
                break; // 末尾まで送り切った
            }
        }

        assert!(
            selectable.iter().all(|&ok| ok),
            "選べないタブが残った: {selectable:?}"
        );
        assert!(
            closable.iter().all(|&ok| ok),
            "閉じられないタブが残った: {closable:?}"
        );
    }

    /// シェブロン 1 回で、切れていたタブがまるごと見える（#1257）。
    #[test]
    fn one_chevron_click_reveals_the_next_tab() {
        let mut tc = overflowing_bar();
        let cut = (0..tc.state.items.len())
            .find(|&i| !fully_visible(&tc, i))
            .expect("切れているタブがある前提");

        click_chevron(&mut tc, scroll::ScrollDir::Right);
        assert!(fully_visible(&tc, cut), "切れていたタブが出てこない");

        // 戻せば元の位置に戻る（送り量は状態として溜め込むが、行き来は対称）。
        click_chevron(&mut tc, scroll::ScrollDir::Left);
        assert_eq!(tc.state.scroll_x, 0);
    }

    /// 端のシェブロンは無効 ＝ 押しても動かず、hover でも光らない（#1257）。
    #[test]
    fn a_chevron_at_the_end_neither_scrolls_nor_lights_up() {
        let mut tc = overflowing_bar();
        let back = lparam_of(scroll_button_center(&tc, scroll::ScrollDir::Left));

        // 先頭では ◀ が無効。
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                back,
            );
        }
        assert_eq!(tc.state.hover.target(), None, "無効なのに光った");
        click_chevron(&mut tc, scroll::ScrollDir::Left);
        assert_eq!(tc.state.scroll_x, 0);

        // 送った後は有効になる。
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                back,
            );
        }
        assert_eq!(
            tc.state.hover.target(),
            Some(TabHoverTarget::Scroll(scroll::ScrollDir::Left))
        );

        // 末尾では ▶ が無効。
        click_chevron(&mut tc, scroll::ScrollDir::Right);
        assert_eq!(tc.state.scroll_x, max);
    }

    /// ホイールで送れて、両端で止まる（#1257）。
    #[test]
    fn the_wheel_scrolls_the_strip_and_stops_at_both_ends() {
        let mut tc = overflowing_bar();
        unsafe {
            event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(-120));
        }
        assert!(tc.state.scroll_x > 0, "手前へ回しても送られない");

        for _ in 0..20 {
            unsafe {
                event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(-120));
            }
        }
        assert_eq!(
            tc.state.scroll_x, tc.state.geometry.max_scroll,
            "末尾で止まる"
        );

        for _ in 0..20 {
            unsafe {
                event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(120));
            }
        }
        assert_eq!(tc.state.scroll_x, 0, "先頭で止まる");
    }

    /// 窓の外のタブへ切り替えたら、そのタブが見えるところまで送る（#1257）。
    ///
    /// `Ctrl+Tab` のようにキーボードから選ばれた場合の経路。選択だけ動いて帯が動かないと、
    /// どのタブに居るのか分からなくなる。
    #[test]
    fn switching_to_a_tab_outside_the_viewport_scrolls_it_into_view() {
        let mut tc = overflowing_bar();
        let last = tc.state.items.len() - 1;
        assert!(
            !fully_visible(&tc, last),
            "最初から見えていたら検証にならない"
        );

        tc.set_current_sel(last);
        assert!(fully_visible(&tc, last), "末尾タブが窓の外のまま");

        tc.set_current_sel(0);
        assert!(fully_visible(&tc, 0));
        assert_eq!(tc.state.scroll_x, 0, "先頭タブなら送りも先頭へ戻る");
    }

    /// 選択が**変わっていない**押し直しでは送らない（#1257）。
    ///
    /// `update_active_tab_text` はキャプションを差し替えるたびに `set_current_sel` を同じ
    /// index で呼ぶ。ここで送ると、手で送った位置が背景の列挙完了のたびに巻き戻る。
    #[test]
    fn re_asserting_the_same_selection_does_not_rewind_the_scroll() {
        let mut tc = overflowing_bar();
        tc.set_current_sel(0);
        assert_eq!(tc.state.scroll_x, 0);

        // 手で末尾まで送る。
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));

        // キャプション更新の経路（`set_item_text` → `set_current_sel` の押し直し）。
        tc.set_item_text(0, "Renamed");
        tc.set_current_sel(0);
        assert_eq!(tc.state.scroll_x, max, "送った位置が巻き戻った");

        // 選択が動いたときは従来どおり送る。
        tc.set_current_sel(1);
        assert!(fully_visible(&tc, 1));
    }

    /// 帯が広がって溢れが解消したら、送りは 0 に戻る（#1257）。
    ///
    /// 送り量を溜めたままだと、収まっているのにタブが左へずれて空白が空く。
    #[test]
    fn widening_the_bar_rewinds_the_scroll() {
        let mut tc = overflowing_bar();
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));

        tc.state.client_width = ROOMY_BAR;
        layout::recompute(&mut tc.state, tc.handle);

        assert!(!tc.state.geometry.overflow, "広げたのに溢れたまま");
        assert_eq!(tc.state.scroll_x, 0);
        assert_eq!(tc.state.layouts[0].tab_rect.left, 0, "左端から並び直す");
    }

    /// 端まで運ぶと帯が送られ、掴んだタブはポインタの下に留まる（#1257 × #901）。
    ///
    /// 移動量をクライアント座標の差分で持つと、送りで配置が左へずれたぶん掴んだタブだけが
    /// 帯と一緒に流れていく。開始点をタブ列座標で持つのはこれを打ち消すため。
    #[test]
    fn dragging_past_the_edge_scrolls_the_strip_under_the_grabbed_tab() {
        let mut tc = overflowing_bar();
        let grabbed = 0;
        let start = center(tc.state.layouts[grabbed].tab_rect);
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(start));
        }

        // 窓の右端より外へ運ぶ。
        let beyond = POINT {
            x: tc.state.geometry.viewport_right + 20,
            y: start.y,
        };
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(MK_LBUTTON.0 as usize),
                lparam_of(beyond),
            );
        }
        assert!(tc.state.drag.is_some(), "しきい値を超えたのに掴めていない");
        assert!(tc.state.drag_scroll_timer, "端に触れたのに送りが始まらない");

        // 掴んだタブを描く位置（丸める前）は送りで動かない。
        let painted = |tc: &TabControl| {
            let d = tc.state.drag.as_ref().unwrap();
            tc.state.layouts[d.index].tab_rect.left + d.dx
        };
        let before = (tc.state.scroll_x, painted(&tc));
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert!(tc.state.scroll_x > before.0, "送られなかった");
        assert_eq!(painted(&tc), before.1, "掴んだタブが帯と一緒に流れた");

        // 末尾まで送ったらタイマーは畳む（帯だけが動き続けない）。
        for _ in 0..500 {
            event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        }
        assert_eq!(tc.state.scroll_x, tc.state.geometry.max_scroll);
        assert!(!tc.state.drag_scroll_timer, "端でタイマーが残った");

        // 末尾まで送ったので、末尾のスロットへ落とせる。
        let d = tc.state.drag.as_ref().unwrap();
        assert_eq!(
            drag::drop_index(&tc.state.layouts, d.index, d.dx, &tc.state.geometry),
            tc.state.items.len() - 1
        );
    }

    /// 掴んだ状態を捨てたら端送りも止まる（#1257）。残すと帯だけが動き続ける。
    #[test]
    fn losing_the_press_stops_the_edge_scrolling() {
        for cancel in ["capture", "delete"] {
            let mut tc = overflowing_bar();
            let start = center(tc.state.layouts[0].tab_rect);
            let beyond = lparam_of(POINT {
                x: tc.state.geometry.viewport_right + 20,
                y: start.y,
            });
            unsafe {
                event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(start));
                event_handler::handle_mouse_move(
                    &mut tc.state,
                    tc.handle,
                    WM_MOUSEMOVE,
                    WPARAM(MK_LBUTTON.0 as usize),
                    beyond,
                );
            }
            assert!(tc.state.drag_scroll_timer, "{cancel}: 前提が崩れた");

            match cancel {
                "capture" => {
                    event_handler::handle_capture_changed(&mut tc.state, tc.handle);
                }
                _ => tc.delete_tab(0),
            }
            assert!(!tc.state.drag_scroll_timer, "{cancel} で送りが残った");
        }
    }

    /// 「+」から外れた位置で離したら発火しない（#679）。押下は必ず畳む。
    #[test]
    fn releasing_away_from_the_new_tab_button_cancels_it() {
        let mut tc = wide_bar_with_abc();
        tc.state.pressed_new_tab = true;
        let on_first_tab = lparam_of(center(tc.state.layouts[0].tab_rect));

        unsafe {
            event_handler::handle_lbutton_up(&mut tc.state, tc.handle, on_first_tab);
        }

        assert!(!tc.state.pressed_new_tab, "押下が残ると次の離しで発火する");
        assert_eq!(
            tc.state.selected_index, None,
            "+ の押下から抜けた先でタブを選ばない"
        );
    }

    /// キャプチャを奪われたら + の押下も畳む（#901 と同じ理由, #679）。
    #[test]
    fn capture_loss_cancels_a_new_tab_press() {
        let mut tc = wide_bar_with_abc();
        tc.state.pressed_new_tab = true;

        event_handler::handle_capture_changed(&mut tc.state, tc.handle);

        assert!(!tc.state.pressed_new_tab);
    }

    /// 「+」の hover はタブの hover と排他（#679）。両方点くと重なった位置で二重に光る。
    #[test]
    fn hovering_the_new_tab_button_clears_the_tab_hover() {
        let mut tc = wide_bar_with_abc();
        set_hover(&mut tc, Some(TabHoverTarget::Tab(1)), Some(1));
        let on_plus = lparam_of(center(new_tab_rect(&tc)));

        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                on_plus,
            );
        }

        assert_eq!(tc.state.hover.target(), Some(TabHoverTarget::NewTab));
        assert_eq!(tc.state.close_hover.target(), None);
    }

    /// 帯から出たら + の hover も消える（#679）。
    #[test]
    fn leaving_the_bar_clears_the_new_tab_hover() {
        let mut tc = wide_bar_with_abc();
        set_hover(&mut tc, Some(TabHoverTarget::NewTab), None);

        unsafe {
            event_handler::handle_mouse_leave(&mut tc.state, tc.handle);
        }

        assert_eq!(tc.state.hover.target(), None);
    }

    /// 読み込み中の印は index ではなく項目に付く（#679）。並べ替え・挿入・削除で追随する。
    #[test]
    fn the_loading_mark_belongs_to_the_tab_not_to_its_position() {
        let mut tc = tab_control_with_abc();
        tc.set_tab_loading(2, true); // C が列挙中

        tc.move_tab(2, 0); // [C, A, B]
        assert_eq!(loading_flags(&tc), vec![true, false, false]);

        tc.insert_tab(0, "D", None); // [D, C, A, B]
        assert_eq!(
            loading_flags(&tc),
            vec![false, true, false, false],
            "新しいタブは読み込み中ではなく、C の印は 1 つ右へずれる"
        );

        tc.delete_tab(0); // [C, A, B]
        assert_eq!(loading_flags(&tc), vec![true, false, false]);
    }

    /// 範囲外の index は黙って捨てる（タブが消えた後に完了通知が届く経路がある）。
    #[test]
    fn setting_loading_out_of_range_is_ignored() {
        let mut tc = tab_control_with_abc();
        tc.set_tab_loading(9, true);
        assert_eq!(loading_flags(&tc), vec![false, false, false]);
    }

    fn loading_flags(tc: &TabControl) -> Vec<bool> {
        tc.state.items.iter().map(|i| i.loading).collect()
    }

    /// タブ列の右端（＝並んでいる全タブの合計幅）。
    fn strip_width(tc: &TabControl) -> i32 {
        tc.state.layouts.last().map_or(0, |l| l.tab_rect.right)
    }

    /// タブに使える幅（+ ボタンのぶんを除いた帯）。
    fn usable_width(tc: &TabControl) -> i32 {
        tc.state.client_width - new_tab_button::reserved_width(tc.state.dpi)
    }

    /// キャプションの長いタブを `count` 枚並べたバー。既定の帯では 4 枚目あたりから圧縮が効く。
    fn bar_with_long_captions(count: usize) -> TabControl {
        let mut tc = make_tab_control();
        for i in 0..count {
            tc.insert_tab(i, "Long Folder Caption", None);
        }
        tc
    }

    /// タブが増えたら幅を詰めて全タブを帯に収める（#1255）。
    ///
    /// 収まっていれば、どのタブもクリックで選択でき、×も押せる。帯との重なりで決まる
    /// 支援技術への `OFFSCREEN` 報告（#1222）も、これで「見えている」に揃う。
    #[test]
    fn every_tab_stays_reachable_once_they_shrink_to_fit() {
        let tc = bar_with_long_captions(10);
        assert!(
            strip_width(&tc) > usable_width(&tc) / 2,
            "圧縮が効かないほど短いキャプションでは前提が崩れる"
        );
        assert!(
            strip_width(&tc) <= usable_width(&tc),
            "タブ列が帯からはみ出した: {} > {}",
            strip_width(&tc),
            usable_width(&tc)
        );

        for i in 0..tc.state.items.len() {
            let l = &tc.state.layouts[i];
            assert_eq!(
                tc.hit_test(center(l.tab_rect)),
                Some(i),
                "{i} 枚目を選べない"
            );
            // ×は自分のタブの内側にあり、その上でも同じタブが当たる（閉じる経路）。
            assert!(
                l.close_btn_rect.left >= l.tab_rect.left,
                "{i} 枚目の×がタブ外"
            );
            assert_eq!(
                event_handler::close_target(&tc.state, center(l.close_btn_rect)),
                Some(i),
                "{i} 枚目を閉じられない"
            );
            // キャプションを描く余地は残る（`DT_END_ELLIPSIS` で省略される）。
            assert!(
                l.text_rect.left < l.text_rect.right,
                "{i} 枚目の文字領域が潰れた"
            );
        }
    }

    /// 帯の幅が変われば詰め直す（`WM_SIZE` が呼ぶのと同じ入口, #1255）。
    ///
    /// 圧縮量は状態として溜め込まないので、広げれば自然幅へ戻る。
    #[test]
    fn resizing_the_bar_recomputes_the_widths() {
        let mut tc = bar_with_long_captions(3);
        let roomy = strip_width(&tc);
        assert!(roomy <= usable_width(&tc), "3 枚なら圧縮せずとも収まる前提");

        tc.state.client_width = 400;
        layout::recompute(&mut tc.state, tc.handle);
        let narrow = strip_width(&tc);
        assert!(narrow < roomy, "狭めたのに詰まらなかった");
        assert!(narrow <= usable_width(&tc), "狭めた帯からはみ出した");

        tc.state.client_width = ROOMY_BAR;
        layout::recompute(&mut tc.state, tc.handle);
        assert_eq!(strip_width(&tc), roomy, "広げても縮んだまま");
    }

    /// ドラッグ並べ替え（#901）の落とし先は圧縮後の幅で決まる（#1255）。
    #[test]
    fn dropping_a_tab_uses_the_shrunken_widths() {
        let tc = bar_with_long_captions(8);
        let w = strip_width(&tc) / 8; // 同じキャプションなので圧縮後は全タブ同じ幅
        assert_eq!(
            tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left,
            w
        );
        assert!(
            w < strip_width(&bar_with_long_captions(1)),
            "圧縮が効いていない ＝ 自然幅で落とし先を測っているだけになる"
        );

        // 圧縮後の幅の半分を超えて動かせば隣のスロットへ移る。
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, w / 2 - 1, &tc.state.geometry),
            0
        );
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, w / 2 + 1, &tc.state.geometry),
            1
        );
        // 端まで届く。
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, 10_000, &tc.state.geometry),
            7
        );
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 7, -10_000, &tc.state.geometry),
            0
        );
    }

    /// 圧縮が効いていれば + ボタン（#679）は右端クランプされず、末尾タブへ重ならない（#1255）。
    #[test]
    fn the_new_tab_button_stops_overlapping_once_tabs_shrink() {
        let tc = bar_with_long_captions(10);
        let plus = new_tab_rect(&tc);
        assert!(plus.left >= strip_width(&tc), "+ が末尾タブへ重なった");
        assert!(plus.right <= tc.state.client_width, "+ が帯の外へ出た");
        assert_eq!(tc.hit_test(center(plus)), None, "+ の下にタブが居る");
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

    /// `NFTB_DRAG_OVER` の戻り値（#1730）は往復する。
    ///
    /// **タブ 0 を `0` で返さない**のが要点——`LRESULT(0)` は「処理しなかった」とも読める値
    /// なので、素直に index を返すと先頭タブへのドロップが「タブではない」に化ける。
    #[test]
    fn the_drag_hit_survives_the_round_trip_through_lresult() {
        for hit in [None, Some(0), Some(1), Some(42)] {
            assert_eq!(decode_drag_hit(encode_drag_hit(hit)), hit);
        }
        assert_eq!(
            encode_drag_hit(None),
            0,
            "タブではない＝`LRESULT(0)`（既定の戻り値と同じ側）"
        );
        assert_ne!(
            encode_drag_hit(Some(0)),
            0,
            "先頭タブは「タブではない」と区別できなければならない"
        );
    }

    // ===== タブのペイン間ドラッグ（#1417）=====

    /// 挿入位置は「x より右に中心があるタブの手前」。幅がまちまちでも両端のスロットへ届く
    /// （並べ替えの #901 で等幅だけのテストが端の欠陥を見逃した教訓）。
    #[test]
    fn cross_drop_slot_splits_each_tab_at_its_center_even_with_uneven_widths() {
        let mut tc = wide_bar_with_abc();
        tc.set_item_text(1, "a much longer caption here");
        let layouts = &tc.state.layouts;
        let widths: Vec<i32> = layouts
            .iter()
            .map(|l| l.tab_rect.right - l.tab_rect.left)
            .collect();
        assert!(
            widths[1] > widths[0],
            "幅が揃っていると境目の検証にならない"
        );

        let first = layouts[0].tab_rect;
        let wide = layouts[1].tab_rect;
        let last = layouts[2].tab_rect;
        assert_eq!(
            drag::cross_drop_slot(layouts, first.left),
            0,
            "先頭の左半分"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, first.right - 1),
            1,
            "先頭の右半分"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, wide.left + 1),
            1,
            "広いタブの左端"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, wide.right - 1),
            2,
            "広いタブの右端"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, last.right - 1),
            3,
            "末尾の右半分"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, last.right + 50),
            3,
            "タブ列の右の余白"
        );
        assert_eq!(drag::cross_drop_slot(&[], 10), 0, "タブが無い帯");
    }

    /// + ボタンの上は複製、帯のそれ以外は移動のスロット、窓の外は落とせない。
    #[test]
    fn cross_drop_target_distinguishes_the_new_tab_button() {
        let tc = wide_bar_with_abc();
        let plus = center(new_tab_button::rect_for(
            &tc.state.layouts,
            &tc.state.geometry,
            tc.state.client_width,
            tc.state.dpi,
        ));
        assert_eq!(
            event_handler::cross_drop_target(&tc.state, plus),
            Some(TabDropTarget::NewTab)
        );
        let on_b = center(tc.state.layouts[1].tab_rect);
        assert!(matches!(
            event_handler::cross_drop_target(&tc.state, on_b),
            Some(TabDropTarget::Slot(1 | 2))
        ));
        let outside = POINT {
            x: tc.state.client_width + 5,
            y: on_b.y,
        };
        assert_eq!(event_handler::cross_drop_target(&tc.state, outside), None);
    }

    /// シェブロン（横スクロールの左右ボタン、#1257）の上は落とせない——見えていないタブの
    /// 位置へ挿すことになるため。
    #[test]
    fn cross_drop_target_rejects_the_scroll_chevrons() {
        let tc = overflowing_bar();
        let chevron = scroll_button_center(&tc, scroll::ScrollDir::Left);
        assert_eq!(event_handler::cross_drop_target(&tc.state, chevron), None);
    }

    /// 符号化は `LRESULT(0)`（処理しなかった）を有効な答えに使わない。
    #[test]
    fn cross_drop_encoding_round_trips() {
        for target in [
            None,
            Some(TabDropTarget::NewTab),
            Some(TabDropTarget::Slot(0)),
            Some(TabDropTarget::Slot(7)),
        ] {
            assert_eq!(decode_cross_drop(encode_cross_drop(target)), target);
        }
        assert_ne!(encode_cross_drop(Some(TabDropTarget::Slot(0))), 0);
    }

    /// 受け側の目印は OVER で立ち LEAVE で倒れる。
    #[test]
    fn cross_drag_over_sets_and_leave_clears_the_hint() {
        let mut tc = wide_bar_with_abc();
        let on_a = center(tc.state.layouts[0].tab_rect);
        let target = event_handler::on_cross_drag_over(&mut tc.state, tc.handle, on_a);
        assert!(target.is_some());
        assert_eq!(tc.state.cross_drop_hint, target);
        event_handler::on_cross_drag_leave(&mut tc.state, tc.handle);
        assert_eq!(tc.state.cross_drop_hint, None);
    }

    /// 反対ペインの帯の上へ運んでいる間は、窓の外に居ても端送りしない。
    #[test]
    fn edge_scrolling_stops_while_over_the_other_pane() {
        let mut tc = overflowing_bar();
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 400,
            pointer_x: tc.state.geometry.viewport_right + 20,
            cross: None,
            split: false,
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(tc.state.drag_scroll_timer, "前提: 窓の外なら送る");

        tc.state.drag.as_mut().unwrap().cross = Some(state::CrossDrag {
            bar: HWND(std::ptr::null_mut()),
            target: TabDropTarget::Slot(0),
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(!tc.state.drag_scroll_timer, "反対ペインの上で送りが残った");
        let before = tc.state.scroll_x;
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert_eq!(tc.state.scroll_x, before, "反対ペインの上で帯が送られた");
    }

    /// 一覧の右端（2 ペイン化の落とし先、#1497）の上に居る間も端送りしない。
    #[test]
    fn edge_scrolling_stops_while_over_the_split_zone() {
        let mut tc = overflowing_bar();
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 400,
            pointer_x: tc.state.geometry.viewport_right + 20,
            cross: None,
            split: false,
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(tc.state.drag_scroll_timer, "前提: 窓の外なら送る");

        tc.state.drag.as_mut().unwrap().split = true;
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(!tc.state.drag_scroll_timer, "右端の上で送りが残った");
        let before = tc.state.scroll_x;
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert_eq!(tc.state.scroll_x, before, "右端の上で帯が送られた");
    }

    /// ドラッグが終わる経路（キャプチャ喪失・タブの増減）では相手への運搬も畳む。
    #[test]
    fn ending_the_drag_abandons_the_cross_pane_target() {
        for cancel in ["capture", "delete"] {
            let mut tc = tab_control_with_abc();
            tc.state.pressed_tab_index = Some(1);
            tc.state.drag = Some(state::TabDrag {
                index: 1,
                origin_x: 5,
                dx: 60,
                pointer_x: 65,
                cross: Some(state::CrossDrag {
                    bar: HWND(std::ptr::null_mut()),
                    target: TabDropTarget::NewTab,
                }),
                split: false,
            });
            match cancel {
                "capture" => {
                    event_handler::handle_capture_changed(&mut tc.state, tc.handle);
                }
                _ => tc.delete_tab(0),
            }
            assert!(tc.state.drag.is_none(), "{cancel} でドラッグが残った");
        }
        // 運搬中のドラッグだけを捨てる経路の単体。
        let mut state = TabState::default();
        state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 0,
            dx: 0,
            pointer_x: 0,
            cross: Some(state::CrossDrag {
                bar: HWND(std::ptr::null_mut()),
                target: TabDropTarget::Slot(2),
            }),
            // 一覧の右端の目印（#1497）も同じ経路で畳む。
            split: true,
        });
        event_handler::abandon_cross_drag(&mut state);
        assert!(
            !state.drag.as_ref().unwrap().split,
            "2 ペイン化の落とし先が残った"
        );
        assert!(
            state.drag.as_ref().unwrap().cross.is_none(),
            "運搬先が残った"
        );
    }

    /// 末尾スロットの縦線は最後のタブの右端に引く。
    #[test]
    fn the_last_slot_line_sits_on_the_right_edge_of_the_last_tab() {
        let tc = wide_bar_with_abc();
        assert_eq!(
            renderer::cross_drop_line_x(&tc.state, 3),
            Some(tc.state.layouts[2].tab_rect.right)
        );
        assert_eq!(
            renderer::cross_drop_line_x(&tc.state, 1),
            Some(tc.state.layouts[1].tab_rect.left)
        );
    }
}
