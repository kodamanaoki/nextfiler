use super::model::{DateTimeParts, Editor, WheelAccumulator};
use windows::Win32::Graphics::Gdi::HFONT;

/// ウィンドウ 1 個ぶんの状態。`GWLP_USERDATA` へ生ポインタで置く。
pub(crate) struct FieldState {
    pub editor: Editor,
    /// `WM_SETFONT` で受け取ったフォント。所有はしない（ダイアログ側が破棄する）。
    pub font: HFONT,
    pub focused: bool,
    pub enabled: bool,
    /// 押下中のスピンボタン（`1` = 上 / `-1` = 下）。
    pub spin_pressed: Option<i32>,
    /// ホイールの端数。
    pub wheel: WheelAccumulator,
}

impl FieldState {
    pub fn new(format: &str) -> Self {
        Self {
            editor: Editor::new(format, DateTimeParts::default()),
            font: HFONT::default(),
            focused: false,
            enabled: true,
            spin_pressed: None,
            wheel: WheelAccumulator::default(),
        }
    }
}
