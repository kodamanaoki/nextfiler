use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::RECT;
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

/// `wnd_proc` から参照するタブバーの状態。
/// `Box<TabState>` として heap に確保し、生ポインタを `GWLP_USERDATA` に格納する。
pub(crate) struct TabState {
    pub(crate) items: Vec<TabItem>,
    pub(crate) layouts: Vec<TabLayout>,
    pub(crate) selected_index: Option<usize>,
    pub(crate) hovered_tab_index: Option<usize>,
    pub(crate) hovered_close_index: Option<usize>,
    pub(crate) pressed_tab_index: Option<usize>,
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    pub(crate) colors: TabColors,
    pub(crate) tracking_mouse: bool,
    /// 最後に支援技術へ WinEvent を送ったときの状態（#1222）。
    /// [`accessible::notify_changes`](super::accessible::notify_changes) だけが読み書きする。
    pub(crate) last_a11y: BarSignature,
}
