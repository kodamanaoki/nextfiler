use super::scroll::{ScrollDir, StripGeometry};
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

pub(crate) struct TabItem {
    pub(crate) caption: String,
    pub(crate) icon: Option<HICON>,
    /// このタブがディレクトリを列挙中か（#679）。立っている間はアイコンの代わりに
    /// スピナーを描く。値の出どころは `Tab::in_flight_listing`（#533）で、
    /// [`set_tab_loading`](crate::presentation::components::specs::TabControlOperation::set_tab_loading)
    /// が押し込む。
    ///
    /// **index ではなく項目に持たせる**のは、タブの増減・並べ替え（#901）で
    /// [`items`](TabState::items) ごと動いてほしいため。別の Vec に持つと `move_tab` の
    /// たびに同じ追随を書く羽目になる。
    pub(crate) loading: bool,
    /// タブロック（#1395）の表示状態。`loading` と同じ理由で**項目に持たせる**——
    /// 別の Vec に持つと挿入・削除・並べ替えのたびに追随を書く羽目になる。値の出どころは
    /// `Tab::attrs.locked` で、
    /// [`set_tab_locked`](crate::presentation::components::specs::TabControlOperation::set_tab_locked)
    /// が押し込む。
    pub(crate) locked: bool,
    /// タブの色分け（#1437）。`locked` と同じ理由で**項目に持たせる**——別の Vec に持つと
    /// 挿入・削除・並べ替えのたびに追随を書く羽目になる。値の出どころは
    /// `TabDecorationManager`（キーはタブが開いているパスの正規 URL）で、
    /// [`set_tab_color`](crate::presentation::components::specs::TabControlOperation::set_tab_color)
    /// が押し込む。
    pub(crate) color: Option<crate::domain::tag::TagColor>,
}

/// 帯の上で hover し得るもの（#682）。× ボタンだけは
/// [`TabState::close_hover`] が別に追う（タブ本体と同時に hover するため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabHoverTarget {
    /// 表示順 `index` のタブ本体。
    Tab(usize),
    /// 新規タブ(+)ボタン（#679）。
    NewTab,
    /// 横スクロールのシェブロン（#1257）。
    Scroll(ScrollDir),
}

pub(crate) struct TabLayout {
    pub(crate) tab_rect: RECT,
    pub(crate) icon_rect: RECT,
    pub(crate) text_rect: RECT,
    pub(crate) close_btn_rect: RECT,
}

/// 進行中のドラッグ並べ替え（#901）。
///
/// 開始は「左ボタンを押したままタブ上を `SM_CXDRAG`/`SM_CYDRAG` より大きく動かしたとき」。
/// 進行中は [`layouts`](TabState::layouts) を作り直さず、掴んだタブだけを描画時に平行移動する。
pub(crate) struct TabDrag {
    /// 掴んだタブの表示順 index。
    pub(crate) index: usize,
    /// 掴んだ時点のカーソル x を**タブ列座標**（クライアント座標 + そのときの
    /// [`scroll_x`](TabState::scroll_x)）で持つ。移動量はここからの差分で求める。
    ///
    /// クライアント座標のままだと、端で帯が送られた（#1257）ときに掴んだタブがポインタから
    /// 置いていかれる — 配置が送りぶん左へずれるのに、差分は変わらないため。タブ列座標なら
    /// 送りが差分へそのまま乗るので、配置のずれと打ち消し合ってポインタの下に留まる。
    pub(crate) origin_x: i32,
    /// 現在の移動量（丸める前の生の差分。窓への収まりは
    /// [`clamp_offset`](super::drag::clamp_offset) が受け持つ）。
    pub(crate) dx: i32,
    /// 直近のカーソル x（クライアント座標）。端での送り（#1257）は `WM_TIMER` で進むので、
    /// ポインタが止まったままでも位置が要る。
    pub(crate) pointer_x: i32,
    /// ポインタが**反対ペインのタブバー**の上にあるとき、その帯と落とし先（#1417）。
    ///
    /// 立っている間は並べ替えではなくペイン間移動の途中なので、端送り（#1257）を止め、掴んだ
    /// タブは元の位置へ戻して描く（自分の帯の中に落とし先があるように見せない）。帯が
    /// 変わったとき・外れたとき・ドラッグが終わる全経路で、相手の帯へ
    /// [`NFTB_TAB_DRAG_LEAVE`](super::NFTB_TAB_DRAG_LEAVE) を送って目印を畳ませる。
    pub(crate) cross: Option<CrossDrag>,
    /// ポインタが**一覧の右端の 2 ペイン化の落とし先**の上にあるか（#1497）。
    ///
    /// 親（メインウィンドウ）が `AppMessage::TabSplitHover` で答えた値で、立っている間は
    /// 親が新しいペインの範囲を目印（`split_drop_overlay`）で示している。ドラッグが終わる
    /// 全経路で目印を消す（`event_handler::abandon_cross_drag`）。
    pub(crate) split: bool,
}

impl TabDrag {
    /// 自分の帯の外（反対ペインの帯 #1417・一覧の右端 #1497）へ運び出している最中か。
    ///
    /// 運び出している間は並べ替えではないので、端送り（#1257）を止め、掴んだタブは元の位置へ
    /// 戻して描く（自分の帯に落とし先があるように見せない）。
    pub(crate) fn is_carried_out(&self) -> bool {
        self.cross.is_some() || self.split
    }
}

/// ペインをまたぐタブドラッグの相手（#1417）。[`TabDrag::cross`] を参照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CrossDrag {
    /// ポインタの下にある反対ペインのタブバー。
    pub(crate) bar: windows::Win32::Foundation::HWND,
    /// その帯が答えた落とし先。
    pub(crate) target: TabDropTarget,
}

/// ペインをまたいで落としたタブの行き先（#1417）。
///
/// 相手の帯が自分の当たり判定から答える（[`NFTB_TAB_DRAG_OVER`](super::NFTB_TAB_DRAG_OVER)）。
/// + ボタン（#679）の上なら複製、それ以外の帯の上なら移動（One Commander と同じ規則）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabDropTarget {
    /// 相手の帯の表示 index `0..=len` の位置へ挿す（移動）。
    Slot(usize),
    /// 相手の帯の + ボタンの上（複製）。
    NewTab,
}

/// `wnd_proc` から参照するタブバーの状態。
/// `Box<TabState>` として heap に確保し、生ポインタを `GWLP_USERDATA` に格納する。
pub(crate) struct TabState {
    pub(crate) items: Vec<TabItem>,
    pub(crate) layouts: Vec<TabLayout>,
    pub(crate) selected_index: Option<usize>,
    /// 帯の上で今 hover しているもの（タブ本体 / + ボタン / シェブロン）と、そこへ出入りする
    /// フェード（#682）。3 つは幾何的に排他（[`tab_at`](super::event_handler::tab_at) が付属物を
    /// 避ける）なので 1 本にまとめられる。
    pub(crate) hover: WindowHoverFade<TabHoverTarget>,
    /// × ボタンの hover とフェード（#682）。
    ///
    /// [`hover`](Self::hover) と分けてあるのは、× がタブ本体の内側にあり**同時に hover する**
    /// ため。1 本の追跡に混ぜると、× へ入った瞬間にタブ本体の面が消えてしまう。
    pub(crate) close_hover: WindowHoverFade<usize>,
    pub(crate) pressed_tab_index: Option<usize>,
    /// 左ボタンを押した位置（#901）。ドラッグ開始のしきい値判定にだけ使う。
    pub(crate) press_origin: Option<POINT>,
    /// 進行中のドラッグ並べ替え（#901）。
    pub(crate) drag: Option<TabDrag>,
    /// 帯の幅（クライアント座標, #679）。`WM_SIZE` で更新する。
    ///
    /// 新規タブ(+)ボタンの位置は末尾タブだけでなく**帯の右端**にも依存する（はみ出したら
    /// 右端へ留める）ため、描画と入力の両方から同じ値を引けるようここに持つ。タブ幅圧縮
    /// （#1255）もここを収まり先にするので、更新したら
    /// [`layout::recompute`](super::layout::recompute) で配置を作り直す。
    pub(crate) client_width: i32,
    /// タブ列を左へ送った量（#1257）。0 が先頭。
    ///
    /// [`layouts`](Self::layouts) には**焼き込み済み**なので、矩形を読む側がここを足す必要は
    /// 無い。書き換える入口は [`scroll::set_scroll`](super::scroll::set_scroll) 1 つだけ。
    pub(crate) scroll_x: i32,
    /// タブを見せる範囲と送り量の上限（#1257）。
    /// [`layout::recompute`](super::layout::recompute) が作り直す。
    pub(crate) geometry: StripGeometry,
    /// 横スクロールのシェブロンを押下中か（#1257）。+ ボタンと同じく、押したボタンの上で
    /// 離したときだけ発火させる。
    pub(crate) pressed_scroll: Option<ScrollDir>,
    /// ホイールの端数（#1257）。高分解能ホイールの `WHEEL_DELTA` 未満の回転を溜める。
    pub(crate) wheel_accum: i32,
    /// ドラッグ中の端送り（#1257）用に `SetTimer` を張っているか。
    pub(crate) drag_scroll_timer: bool,
    /// ファイルドラッグが今どのタブの上に滞留しているか（#1498）。`NFTB_DRAG_OVER` で更新し、
    /// **変わったときだけ**自動切替タイマーを張り直す（同じタブに留まっている間は数え続ける）。
    ///
    /// 選択中のタブは対象にしない（[`hover_switch_target`](super::event_handler::hover_switch_target)）
    /// ため、1 度切り替わると同じ位置では二度と発火しない ＝ 連続発火の歯止めも兼ねる。
    pub(crate) drag_hover_tab: Option<usize>,
    /// 自動切替（#1498）用に `SetTimer` を張っているか。
    pub(crate) drag_switch_timer: bool,
    /// 滞留している位置（帯のクライアント座標, #1498）。`NFTB_DRAG_OVER` のたびに更新する。
    ///
    /// **タイマーを張ってから配置が動くことがある**（キャプション更新・リサイズ・DPI 変更は
    /// タブの増減を伴わないので `forget_press` を通らない）。ポインタが静止していると次の
    /// `DragOver` も来ないため、index だけを持っていると**カーソルの下に無いタブへ切り替わる**。
    /// 発火時にこの点を引き直して確かめる（[`take_drag_switch_message`]）。
    ///
    /// [`take_drag_switch_message`]: super::event_handler::take_drag_switch_message
    pub(crate) drag_hover_pt: POINT,
    /// 新規タブ(+)ボタンを押下中か（#679）。押下したボタンの上で離したときだけ発火させる。
    pub(crate) pressed_new_tab: bool,
    /// 開いている右クリックメニューが対象にしているタブ（#1734）。
    ///
    /// **破壊的な項目（他 / 左 / 右を閉じる）の基準を目に見えるようにするためだけにある。**
    /// メニューは押したタブを対象に取るが、選択もアクティブ化もしない設計なので、これが
    /// 無いと「どのタブを基準に閉じようとしているか」を確かめる手段が画面上に 1 つも無い
    /// ——ポインタの hover はポップアップがキャプチャを取った時点で消える。
    ///
    /// 立てるのはメニューを開く直前、倒すのは閉じた直後（[`MainWindowActions`] の 1 往復）。
    /// 選択とは別の状態にしてあるのは、表に出ているタブを動かさないため。
    ///
    /// [`MainWindowActions`]: crate::presentation::windows::main_window_actions::MainWindowActions
    pub(crate) menu_target: Option<usize>,
    /// 反対ペインから運ばれてきたタブの落とし先の目印（#1417）。`NFTB_TAB_DRAG_OVER` で立ち、
    /// `NFTB_TAB_DRAG_LEAVE` で倒れる。スロットなら挿入位置に縦線を、+ ボタンならその hover を描く。
    pub(crate) cross_drop_hint: Option<TabDropTarget>,
    /// スピナーのコマ番号（#679）。`WM_TIMER` ごとに 1 増える。剰余は
    /// [`spinner::arc_start_degrees`](super::spinner::arc_start_degrees) が畳む。
    pub(crate) spinner_phase: u32,
    /// スピナー用の `SetTimer` を張っているか（#679）。読み込み中のタブが 1 枚も無くなったら
    /// 落とす。アニメーション無効設定（`SPI_GETCLIENTAREAANIMATION`）では最初から張らない。
    pub(crate) spinner_timer: bool,
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    pub(crate) colors: TabColors,
    pub(crate) tracking_mouse: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub(crate) last_a11y: BarSignature,
    /// 言語切替（#1667）の版数（#1437）。タブの支援技術向け名前は色名を**今のロケールで**
    /// 訳すが、変化検知の digest は訳す前の材料（キャプションと色）しか畳まないので、言語だけが
    /// 変わっても値が動かない。`apply_accessible_name`（言語切替の入口）がこれを進めて digest に
    /// 混ぜる。`&self` の口から進めるので `Cell`。
    pub(crate) locale_epoch: std::cell::Cell<u32>,
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            layouts: Vec::new(),
            selected_index: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            close_hover: WindowHoverFade::new(super::CLOSE_FADE_TIMER_ID),
            pressed_tab_index: None,
            press_origin: None,
            drag: None,
            // 生成時のプレースホルダー幅（`TabControl::new` が `CreateWindowExW` へ渡す値）。
            // 実寸は最初の `WM_SIZE` で入る。
            client_width: crate::presentation::constants::layout::TAB_MIN_WIDTH,
            scroll_x: 0,
            geometry: StripGeometry::default(),
            pressed_scroll: None,
            wheel_accum: 0,
            drag_scroll_timer: false,
            drag_hover_tab: None,
            drag_switch_timer: false,
            drag_hover_pt: POINT::default(),
            pressed_new_tab: false,
            menu_target: None,
            cross_drop_hint: None,
            spinner_phase: 0,
            spinner_timer: false,
            font: HFONT::default(),
            // 実 DPI は生成直後に `set_dpi` が与える。0 だとレイアウトが潰れるので
            // 等倍（96）から始める。
            dpi: 96,
            colors: TabColors::default(),
            tracking_mouse: false,
            last_a11y: BarSignature::default(),
            locale_epoch: std::cell::Cell::new(0),
        }
    }
}
