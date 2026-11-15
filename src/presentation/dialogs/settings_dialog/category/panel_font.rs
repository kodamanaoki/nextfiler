use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::UPDOWN_CLASS;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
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
/// The range of the size spin, in pt.
const SIZE_MIN: i32 = 6;
const SIZE_MAX: i32 = 72;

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
// The up-down sits right after its edit, as tall as it. Without `UDS_ALIGNRIGHT` the control never
// places itself, so it needs a rect of its own (#3010); 17 is the width Windows gives an up-down at
// 96 DPI. A rect of our own, rather than `UDS_ALIGNRIGHT`, keeps `reposition` simple: the aligned
// form shrinks its buddy, and putting the edit back to `SIZE_EDIT` on a DPI change would undo it.
const SIZE_SPIN: (i32, i32, i32, i32) = (SIZE_EDIT.0 + SIZE_EDIT.2, SIZE_EDIT.1, 17, SIZE_EDIT.3);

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
        .rect(SIZE_SPIN.0, SIZE_SPIN.1, SIZE_SPIN.2, SIZE_SPIN.3)
        .id(ID_FONT_SIZE_SPIN)
        .build()?;
    // Taking its buddy at creation (`UDS_AUTOBUDDY`) resets the up-down's width to the system
    // default of the process DPI, not of `dpi` (measured: 26 px for a 17 px rect at 96 DPI), so the
    // rect is set again once the buddy is taken.
    place_spin(size_spin, dpi);

    // An unset size stays unset (#3028): the edit is left empty, and an empty edit is written back
    // as `None`, so the type ramp keeps its per-style sizes. An arrow press on the empty edit starts
    // from the bottom of the range whatever the position (measured: the up-down reads the empty
    // buddy as `SIZE_MIN`), so the position of an unset size is that.
    let font_size_init = theme_config.font_size.unwrap_or(SIZE_MIN);
    unsafe {
        SendMessageW(
            size_spin,
            UDM_SETRANGE32,
            Some(WPARAM(SIZE_MIN as usize)),
            Some(LPARAM(SIZE_MAX as isize)),
        );
        SendMessageW(
            size_spin,
            UDM_SETPOS32,
            Some(WPARAM(0)),
            Some(LPARAM(font_size_init as isize)),
        );
        if theme_config.font_size.is_none() {
            // `UDS_SETBUDDYINT` has just written the position into the edit.
            let _ = SetWindowTextW(size_edit, w!(""));
        }
    }

    DialogHelper::apply_font_to_controls(parent, &FONT_IDS, h_font);

    Ok(Box::new(FontPanel {
        container: parent,
        family_edit,
        size_edit,
        size_spin,
    }))
}

/// The `font_size` to save for the text of the size edit.
///
/// An empty edit means "not set" (#3028). A number is clamped to the spin's range. Text that is not
/// a number keeps `current`, the size already in the config. The up-down cannot be asked instead:
/// for such text it reports a position of its own, which would be saved as a size the user never
/// chose.
fn size_from_edit(text: &str, current: Option<i32>) -> Option<i32> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    match text.parse::<i64>() {
        Ok(n) => Some(n.clamp(SIZE_MIN as i64, SIZE_MAX as i64) as i32),
        Err(_) => current,
    }
}

/// The text of an edit control.
fn edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(edit, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..copied])
    }
}

/// Puts the size's up-down at [`SIZE_SPIN`] scaled to `dpi`.
fn place_spin(spin: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    unsafe {
        let _ = SetWindowPos(
            spin,
            None,
            s(SIZE_SPIN.0, dpi),
            s(SIZE_SPIN.1, dpi),
            s(SIZE_SPIN.2, dpi),
            s(SIZE_SPIN.3, dpi),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

impl SettingsPanel for FontPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let family = Some(edit_text(self.family_edit)).filter(|text| !text.is_empty());

        let mut theme = config.theme.clone().unwrap_or_default();
        theme.font_family = family;
        theme.font_size = size_from_edit(&edit_text(self.size_edit), theme.font_size);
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
        place_spin(self.size_spin, dpi);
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
            SIZE_SPIN,
        ]);
    }

    /// Creates the panel on `config` in a hidden host, runs `edit` on the size edit, and returns
    /// the size edit's text and the `font_size` the panel writes back over `config`.
    fn save_with(config: &Config, edit: impl FnOnce(HWND)) -> (String, Option<i32>) {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

        let host = PanelHost::hidden();
        let panel = create(host.container(), HFONT::default(), 96, config).unwrap();
        let size_edit = host.control(ID_FONT_SIZE_EDIT);
        edit(size_edit);
        let shown = edit_text(size_edit);
        let mut saved = config.clone();
        panel.write_to_config(&mut saved);
        (shown, saved.theme.and_then(|t| t.font_size))
    }

    fn with_size(size: Option<i32>) -> Config {
        Config {
            theme: Some(crate::domain::config::ThemeConfig {
                font_size: size,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn type_into(edit: HWND, text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SetWindowTextW(edit, windows::core::PCWSTR(wide.as_ptr())).unwrap();
        }
    }

    /// #3028: Saving the dialog over a config without `font_size` leaves it unset. It used to show
    /// 11 and save `Some(11)`, which replaced every per-style size of the type ramp with 11 pt.
    #[test]
    fn an_unset_size_stays_unset_after_saving() {
        for config in [Config::default(), with_size(None)] {
            let (shown, saved) = save_with(&config, |_| {});
            assert_eq!(shown, "", "an unset size shows an empty edit");
            assert_eq!(saved, None, "an unset size is written back as unset");
        }
    }

    /// A size the user set is shown and saved as it is.
    #[test]
    fn a_chosen_size_is_still_saved() {
        let (shown, saved) = save_with(&with_size(Some(14)), |_| {});
        assert_eq!(shown, "14");
        assert_eq!(saved, Some(14));
    }

    /// Emptying the edit goes back to the type ramp's sizes.
    #[test]
    fn clearing_the_size_returns_to_the_default() {
        let (_, saved) = save_with(&with_size(Some(14)), |edit| type_into(edit, ""));
        assert_eq!(saved, None);
    }

    /// Text that is not a number keeps the size the config already has. Reading the up-down for it
    /// instead returns its own position, so an unset size was saved as 11 again (#3028).
    #[test]
    fn text_that_is_not_a_number_keeps_the_saved_size() {
        for text in ["abc", "１２", "12pt"] {
            let (_, saved) = save_with(&Config::default(), |edit| type_into(edit, text));
            assert_eq!(saved, None, "'{text}' over an unset size");
            let (_, saved) = save_with(&with_size(Some(14)), |edit| type_into(edit, text));
            assert_eq!(saved, Some(14), "'{text}' over 14");
        }
    }

    /// A number outside the spin's range is saved at the nearest end of the range.
    #[test]
    fn a_number_out_of_range_is_clamped_to_the_spin() {
        for (text, expected) in [
            ("100", SIZE_MAX),
            ("0", SIZE_MIN),
            ("-3", SIZE_MIN),
            (" 9 ", 9),
        ] {
            let (_, saved) = save_with(&Config::default(), |edit| type_into(edit, text));
            assert_eq!(saved, Some(expected), "'{text}'");
        }
    }

    /// An arrow press on the empty edit of an unset size puts a size in it, and that size is saved.
    /// The up-down reads the empty edit as the bottom of the range, so it is the one above it.
    #[test]
    fn an_arrow_press_on_an_unset_size_saves_the_size_it_shows() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
        use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;

        let (shown, saved) = save_with(&Config::default(), |edit| unsafe {
            SendMessageW(
                edit,
                WM_KEYDOWN,
                Some(WPARAM(VK_UP.0 as usize)),
                Some(LPARAM(0)),
            );
        });
        let expected = SIZE_MIN + 1;
        assert_eq!(shown, expected.to_string());
        assert_eq!(saved, Some(expected));
    }

    /// A size typed into the empty edit of an unset size is saved.
    #[test]
    fn typing_a_size_into_the_empty_field_saves_it() {
        let (_, saved) = save_with(&Config::default(), |edit| type_into(edit, "13"));
        assert_eq!(saved, Some(13));
    }

    /// The size's up-down shows right after its edit, as tall as it, both as created and after a
    /// DPI change (#3010). It used to be created at 0x0 and never placed, so the arrows were never
    /// on the screen.
    #[test]
    fn the_size_spin_sits_beside_its_edit_at_every_dpi() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::MapWindowPoints;
        use windows::Win32::UI::WindowsAndMessaging::{GetDlgItem, GetWindowRect};

        let scaled =
            |r: (i32, i32, i32, i32), dpi| (s(r.0, dpi), s(r.1, dpi), s(r.2, dpi), s(r.3, dpi));

        // Created at each DPI (the `create` path), and created at 96 then moved to 144 (the
        // `reposition` path of a DPI change).
        for (created_at, dpi) in [(96, 96), (144, 144), (96, 144)] {
            let host = PanelHost::visible();
            let panel = create(
                host.container(),
                HFONT::default(),
                created_at,
                &Config::default(),
            )
            .unwrap();
            if dpi != created_at {
                panel.reposition(dpi);
            }
            let rect_of = |id: i32| {
                let control = unsafe { GetDlgItem(Some(host.container()), id) }.unwrap();
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(control, &mut rc);
                }
                let mut points = [
                    POINT {
                        x: rc.left,
                        y: rc.top,
                    },
                    POINT {
                        x: rc.right,
                        y: rc.bottom,
                    },
                ];
                unsafe {
                    MapWindowPoints(None, Some(host.container()), &mut points);
                }
                (
                    points[0].x,
                    points[0].y,
                    points[1].x - points[0].x,
                    points[1].y - points[0].y,
                )
            };
            let case = format!("created at {created_at} dpi, shown at {dpi} dpi");
            let edit = rect_of(ID_FONT_SIZE_EDIT);
            let spin = rect_of(ID_FONT_SIZE_SPIN);
            assert_eq!(edit, scaled(SIZE_EDIT, dpi), "edit {case}");
            assert_eq!(spin, scaled(SIZE_SPIN, dpi), "spin {case}");
            assert_eq!(
                spin.0,
                edit.0 + edit.2,
                "spin starts where the edit ends {case}"
            );
            assert_eq!(
                (spin.1, spin.3),
                (edit.1, edit.3),
                "spin as tall as the edit {case}"
            );
        }
    }
}
