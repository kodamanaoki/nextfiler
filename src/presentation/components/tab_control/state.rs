use crate::presentation::accessibility::bar::BarSignature;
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
    /// 掴んだ時点のカーソル x。移動量はここからの差分で求める。
    pub(crate) origin_x: i32,
    /// 現在の移動量（丸める前の生の差分。帯への収まりは
    /// [`clamp_offset`](super::drag::clamp_offset) が受け持つ）。
    pub(crate) dx: i32,
}

/// `wnd_proc` から参照するタブバーの状態。
/// `Box<TabState>` として heap に確保し、生ポインタを `GWLP_USERDATA` に格納する。
pub(crate) struct TabState {
    pub(crate) items: Vec<TabItem>,
    pub(crate) layouts: Vec<TabLayout>,
    pub(crate) selected_index: Option<usize>,
    pub(crate) hovered_tab_index: Option<usize>,
    pub(crate) hovered_close_index: Option<usize>,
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
    /// 新規タブ(+)ボタン上にカーソルがあるか（#679）。
    pub(crate) hovered_new_tab: bool,
    /// 新規タブ(+)ボタンを押下中か（#679）。押下したボタンの上で離したときだけ発火させる。
    pub(crate) pressed_new_tab: bool,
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
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            layouts: Vec::new(),
            selected_index: None,
            hovered_tab_index: None,
            hovered_close_index: None,
            pressed_tab_index: None,
            press_origin: None,
            drag: None,
            // 生成時のプレースホルダー幅（`TabControl::new` が `CreateWindowExW` へ渡す値）。
            // 実寸は最初の `WM_SIZE` で入る。
            client_width: crate::presentation::constants::layout::TAB_MIN_WIDTH,
            hovered_new_tab: false,
            pressed_new_tab: false,
            spinner_phase: 0,
            spinner_timer: false,
            font: HFONT::default(),
            // 実 DPI は生成直後に `set_dpi` が与える。0 だとレイアウトが潰れるので
            // 等倍（96）から始める。
            dpi: 96,
            colors: TabColors::default(),
            tracking_mouse: false,
            last_a11y: BarSignature::default(),
        }
    }
}
