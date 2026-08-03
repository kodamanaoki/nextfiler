use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

pub(crate) struct TabItem {
    pub(crate) caption: String,
    pub(crate) icon: Option<HICON>,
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
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    pub(crate) colors: TabColors,
    pub(crate) tracking_mouse: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub(crate) last_a11y: BarSignature,
}
