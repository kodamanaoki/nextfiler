use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::UPDOWN_CLASS;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextLengthW, GetWindowTextW, SendMessageW, WINDOW_STYLE, WS_BORDER, WS_CHILD,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{ControlBuilder, NoTabStop};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_X, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_FONT_FAMILY_LABEL: i32 = 600;
pub const ID_FONT_FAMILY_EDIT: i32 = 601;
pub const ID_FONT_SIZE_LABEL: i32 = 602;
pub const ID_FONT_SIZE_EDIT: i32 = 603;
pub const ID_FONT_SIZE_SPIN: i32 = 604;

const UDS_SETBUDDYINT: u32 = 0x0002;
const UDS_AUTOBUDDY: u32 = 0x0010;
const UDS_ARROWKEYS: u32 = 0x0020;
const UDM_SETRANGE32: u32 = 0x046F;
const UDM_SETPOS32: u32 = 0x0471;
const UDM_GETPOS32: u32 = 0x0472;

const FONT_IDS: [i32; 4] = [
    ID_FONT_FAMILY_LABEL,
    ID_FONT_FAMILY_EDIT,
    ID_FONT_SIZE_LABEL,
    ID_FONT_SIZE_EDIT,
];

/// The panel of the Font category. It holds the font name edit and the size spin.
///
/// It shares the same `config.theme` as the theme mode (`ThemePanel`), but since they clone,
/// modify and store in index order (Theme=4 → Font=5), they do not destroy each other.
pub struct FontPanel {
    container: HWND,
    family_edit: HWND,
    size_edit: HWND,
    size_spin: HWND,
}

// The rectangles of the controls (96 DPI, `(x, y, width, height)`). `create` and `reposition` both
// look at these constants.
const FAMILY_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 12, 100, 20);
const FAMILY_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 36, 240, 24);
const SIZE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 72, 100, 20);
const SIZE_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 96, 60, 24);

/// Creates the controls of the Font panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let theme_config = config.theme.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-font-family-label"))
        .rect(
            FAMILY_LABEL.0,
            FAMILY_LABEL.1,
            FAMILY_LABEL.2,
            FAMILY_LABEL.3,
        )
        .id(ID_FONT_FAMILY_LABEL)
        .build()?;

    let family_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&theme_config.font_family.clone().unwrap_or_default())
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(FAMILY_EDIT.0, FAMILY_EDIT.1, FAMILY_EDIT.2, FAMILY_EDIT.3)
        .id(ID_FONT_FAMILY_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-font-size-label"))
        .rect(SIZE_LABEL.0, SIZE_LABEL.1, SIZE_LABEL.2, SIZE_LABEL.3)
        .id(ID_FONT_SIZE_LABEL)
        .build()?;

    let size_edit = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER)
        .rect(SIZE_EDIT.0, SIZE_EDIT.1, SIZE_EDIT.2, SIZE_EDIT.3)
        .id(ID_FONT_SIZE_EDIT)
        .build()?;

    let size_spin = ControlBuilder::new(parent, dpi)
        .class(UPDOWN_CLASS)
        .no_tab_stop(NoTabStop::BuddySpinner)
        .style(
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(UDS_AUTOBUDDY | UDS_SETBUDDYINT | UDS_ARROWKEYS),
        )
        .rect(0, 0, 0, 0)
        .id(ID_FONT_SIZE_SPIN)
        .build()?;

    let font_size_init = theme_config.font_size.unwrap_or(11);
    unsafe {
        SendMessageW(size_spin, UDM_SETRANGE32, Some(WPARAM(6)), Some(LPARAM(72)));
        SendMessageW(
            size_spin,
            UDM_SETPOS32,
            Some(WPARAM(0)),
            Some(LPARAM(font_size_init as isize)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &FONT_IDS, h_font);

    Ok(Box::new(FontPanel {
        container: parent,
        family_edit,
        size_edit,
        size_spin,
    }))
}

impl SettingsPanel for FontPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let family = unsafe {
            let len = GetWindowTextLengthW(self.family_edit);
            if len > 0 {
                let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
                GetWindowTextW(self.family_edit, &mut buf);
                let text = String::from_utf16_lossy(&buf[..len as usize]);
                if text.is_empty() { None } else { Some(text) }
            } else {
                None
            }
        };

        let size = unsafe {
            let pos = SendMessageW(
                self.size_spin,
                UDM_GETPOS32,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as i32;
            if pos > 0 { Some(pos) } else { None }
        };

        let mut theme = config.theme.clone().unwrap_or_default();
        theme.font_family = family;
        theme.font_size = size;
        config.theme = Some(theme);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_FONT_FAMILY_LABEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(FAMILY_LABEL.0, dpi),
                    s(FAMILY_LABEL.1, dpi),
                    s(FAMILY_LABEL.2, dpi),
                    s(FAMILY_LABEL.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.family_edit,
                None,
                s(FAMILY_EDIT.0, dpi),
                s(FAMILY_EDIT.1, dpi),
                s(FAMILY_EDIT.2, dpi),
                s(FAMILY_EDIT.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_FONT_SIZE_LABEL) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    s(SIZE_LABEL.0, dpi),
                    s(SIZE_LABEL.1, dpi),
                    s(SIZE_LABEL.2, dpi),
                    s(SIZE_LABEL.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.size_edit,
                None,
                s(SIZE_EDIT.0, dpi),
                s(SIZE_EDIT.1, dpi),
                s(SIZE_EDIT.2, dpi),
                s(SIZE_EDIT.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &FONT_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog("settings-font-family-label", FAMILY_LABEL.2, 0);
        lc::assert_line_fits_in_every_catalog("settings-font-size-label", SIZE_LABEL.2, 0);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            FAMILY_LABEL,
            FAMILY_EDIT,
            SIZE_LABEL,
            SIZE_EDIT,
        ]);
    }
}
