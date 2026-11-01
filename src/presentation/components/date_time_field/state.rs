use super::model::{DateTimeParts, Editor, WheelAccumulator};
use windows::Win32::Graphics::Gdi::HFONT;

/// The state of one window. Stored as a raw pointer in `GWLP_USERDATA`.
pub(crate) struct FieldState {
    pub editor: Editor,
    /// The font received with `WM_SETFONT`. Not owned (the dialog side destroys it).
    pub font: HFONT,
    pub focused: bool,
    pub enabled: bool,
    /// The spin button being pressed (`1` = up / `-1` = down).
    pub spin_pressed: Option<i32>,
    /// The wheel remainder.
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
