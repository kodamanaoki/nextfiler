use crate::presentation::theme::Theme;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct ThemeState {
    pub theme: Theme,
    pub language: Option<String>,
    pub h_font: Option<HFONT>,
    pub ui_font: Option<HFONT>,
    /// Font for auxiliary information such as the status bar (type ramp Caption, 12px; #673)
    pub caption_font: Option<HFONT>,
}

impl ThemeState {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            language: None,
            h_font: None,
            ui_font: None,
            caption_font: None,
        }
    }

    pub fn update_dpi(&mut self, dpi: u32) {
        self.theme.dpi = dpi;
    }
}
