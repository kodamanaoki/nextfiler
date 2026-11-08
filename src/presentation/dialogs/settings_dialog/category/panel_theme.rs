use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_RADIO_THEME_SYSTEM: i32 = 500;
pub const ID_RADIO_THEME_LIGHT: i32 = 501;
pub const ID_RADIO_THEME_DARK: i32 = 502;
pub const ID_THEME_EFFECTS_LABEL: i32 = 503;
pub const ID_CHECK_THEME_BACKDROP: i32 = 504;
pub const ID_CHECK_THEME_ANIMATIONS: i32 = 505;
pub const ID_THEME_EFFECTS_DESC: i32 = 506;

const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The setting values of the render effects (#1421). Checked means "leave it to auto-detection",
/// and clearing it forces them off.
const EFFECT_AUTO: &str = "auto";
const EFFECT_OFF: &str = "off";

// The line pitch is 96dpi-based. The radios stay at 44/72/100 as before, and the render effects
// are added below them.
const MODE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 12, 120, 20);
const MODE_SYSTEM: (i32, i32, i32, i32) = (CONTENT_X, 40, 160, 24);
const MODE_LIGHT: (i32, i32, i32, i32) = (CONTENT_X, 68, 160, 24);
const MODE_DARK: (i32, i32, i32, i32) = (CONTENT_X, 96, 160, 24);
const EFFECTS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 136, CONTENT_W, 20);
const EFFECTS_BACKDROP: (i32, i32, i32, i32) = (CONTENT_X, 164, CONTENT_W, 24);
const EFFECTS_ANIMATIONS: (i32, i32, i32, i32) = (CONTENT_X, 192, CONTENT_W, 24);
// The description gets room for **5 lines**. The height is decided by the language that takes the
// most space, and `the_labels_fit_in_every_catalog` measures every catalog.
const EFFECTS_DESC: (i32, i32, i32, i32) = (CONTENT_X, 224, CONTENT_W, 100);

const THEME_IDS: [i32; 7] = [
    ID_RADIO_THEME_SYSTEM,
    ID_RADIO_THEME_LIGHT,
    ID_RADIO_THEME_DARK,
    ID_THEME_EFFECTS_LABEL,
    ID_CHECK_THEME_BACKDROP,
    ID_CHECK_THEME_ANIMATIONS,
    ID_THEME_EFFECTS_DESC,
];

/// The panel of the Theme category. It holds the radio buttons for the theme mode
/// (system/light/dark) and the check boxes for manually turning the render effects off (#1421).
///
/// The theme mode goes to `config.theme.mode` and the font settings (`font_family`/`font_size`)
/// go to `FontPanel`, but both clone `config.theme`, modify it and store it back. The panels run
/// `write_to_config` in index order (Theme=4 → Font=5), so the two writes do not destroy each
/// other.
pub struct ThemePanel {
    container: HWND,
    system: HWND,
    light: HWND,
    dark: HWND,
    backdrop: HWND,
    animations: HWND,
}

/// Maps the check state to the string to be saved. **Checked = `"auto"`** (leave it to
/// auto-detection), and only when cleared, `"off"`.
///
/// `"on"` is not written because this setting means "do not kill the auto-detection", not "always
/// show" (High Contrast and the OS animation setting take effect even with `"auto"`).
fn effect_value(checked: bool) -> &'static str {
    if checked { EFFECT_AUTO } else { EFFECT_OFF }
}

/// Creates the controls of the Theme panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let theme_config = config.theme.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(MODE_LABEL.0, MODE_LABEL.1, MODE_LABEL.2, MODE_LABEL.3)
        .build()?;

    let system = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-system"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_SYSTEM.0, MODE_SYSTEM.1, MODE_SYSTEM.2, MODE_SYSTEM.3)
        .id(ID_RADIO_THEME_SYSTEM)
        .build()?;

    let light = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-light"))
        .group_member(GroupMember::Radio)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_LIGHT.0, MODE_LIGHT.1, MODE_LIGHT.2, MODE_LIGHT.3)
        .id(ID_RADIO_THEME_LIGHT)
        .build()?;

    let dark = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-dark"))
        .group_member(GroupMember::Radio)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
        .rect(MODE_DARK.0, MODE_DARK.1, MODE_DARK.2, MODE_DARK.3)
        .id(ID_RADIO_THEME_DARK)
        .build()?;

    // Manually turning the render effects off (#1421). The radio group is closed by this label —
    // `ControlBuilder` attaches `WS_GROUP` by default, so there is nothing to write to close it
    // (#1697).
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-effects-label"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            EFFECTS_LABEL.0,
            EFFECTS_LABEL.1,
            EFFECTS_LABEL.2,
            EFFECTS_LABEL.3,
        )
        .id(ID_THEME_EFFECTS_LABEL)
        .build()?;

    let backdrop = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-effects-backdrop"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            EFFECTS_BACKDROP.0,
            EFFECTS_BACKDROP.1,
            EFFECTS_BACKDROP.2,
            EFFECTS_BACKDROP.3,
        )
        .id(ID_CHECK_THEME_BACKDROP)
        .build()?;

    let animations = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-theme-effects-animations"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            EFFECTS_ANIMATIONS.0,
            EFFECTS_ANIMATIONS.1,
            EFFECTS_ANIMATIONS.2,
            EFFECTS_ANIMATIONS.3,
        )
        .id(ID_CHECK_THEME_ANIMATIONS)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-theme-effects-description"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect(
            EFFECTS_DESC.0,
            EFFECTS_DESC.1,
            EFFECTS_DESC.2,
            EFFECTS_DESC.3,
        )
        .id(ID_THEME_EFFECTS_DESC)
        .build()?;

    unsafe {
        let (sys_chk, light_chk, dark_chk) = match theme_config.mode.as_str() {
            "light" => (BST_UNCHECKED, BST_CHECKED, BST_UNCHECKED),
            "dark" => (BST_UNCHECKED, BST_UNCHECKED, BST_CHECKED),
            _ => (BST_CHECKED, BST_UNCHECKED, BST_UNCHECKED),
        };
        SendMessageW(system, BM_SETCHECK, Some(WPARAM(sys_chk)), Some(LPARAM(0)));
        SendMessageW(light, BM_SETCHECK, Some(WPARAM(light_chk)), Some(LPARAM(0)));
        SendMessageW(dark, BM_SETCHECK, Some(WPARAM(dark_chk)), Some(LPARAM(0)));

        // The initial state is decided with the same predicate as the resolving side ("auto", an
        // unknown value and a blank are all checked = auto-detection).
        let check = |on: bool| if on { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(
            backdrop,
            BM_SETCHECK,
            Some(WPARAM(check(theme_config.backdrop_allowed()))),
            Some(LPARAM(0)),
        );
        SendMessageW(
            animations,
            BM_SETCHECK,
            Some(WPARAM(check(theme_config.animations_allowed()))),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &THEME_IDS, h_font);

    Ok(Box::new(ThemePanel {
        container: parent,
        system,
        light,
        dark,
        backdrop,
        animations,
    }))
}

impl SettingsPanel for ThemePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let is_checked = |hwnd: HWND| -> bool {
            let r = unsafe {
                SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize
            };
            r == BST_CHECKED
        };
        let mode = if is_checked(self.dark) {
            "dark"
        } else if is_checked(self.light) {
            "light"
        } else {
            "system"
        };
        let mut theme = config.theme.clone().unwrap_or_default();
        theme.mode = mode.to_string();
        theme.backdrop = effect_value(is_checked(self.backdrop)).to_string();
        theme.animations = effect_value(is_checked(self.animations)).to_string();
        config.theme = Some(theme);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            for (id, rect) in [
                (ID_THEME_EFFECTS_LABEL, EFFECTS_LABEL),
                (ID_THEME_EFFECTS_DESC, EFFECTS_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.system, MODE_SYSTEM);
        place(self.light, MODE_LIGHT);
        place(self.dark, MODE_DARK);
        place(self.backdrop, EFFECTS_BACKDROP);
        place(self.animations, EFFECTS_ANIMATIONS);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &THEME_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ThemeConfig;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog("settings-theme-label", MODE_LABEL.2, 0);
        lc::assert_check_fits_in_every_catalog("settings-theme-system", MODE_SYSTEM.2);
        lc::assert_check_fits_in_every_catalog("settings-theme-light", MODE_LIGHT.2);
        lc::assert_check_fits_in_every_catalog("settings-theme-dark", MODE_DARK.2);
        lc::assert_line_fits_in_every_catalog("settings-theme-effects-label", EFFECTS_LABEL.2, 0);
        lc::assert_check_fits_in_every_catalog(
            "settings-theme-effects-backdrop",
            EFFECTS_BACKDROP.2,
        );
        lc::assert_check_fits_in_every_catalog(
            "settings-theme-effects-animations",
            EFFECTS_ANIMATIONS.2,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-theme-effects-description",
            EFFECTS_DESC.2,
            EFFECTS_DESC.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            MODE_LABEL,
            MODE_SYSTEM,
            MODE_LIGHT,
            MODE_DARK,
            EFFECTS_LABEL,
            EFFECTS_BACKDROP,
            EFFECTS_ANIMATIONS,
            EFFECTS_DESC,
        ]);
    }

    /// #1681: The controls in the panel take part in the Tab cycle, and the theme radios are
    /// closed within their group for the arrow keys (the same shape as `panel_tab`).
    #[test]
    fn the_theme_radios_form_a_group_reachable_by_tab() {
        let host = PanelHost::visible();
        create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("cannot create the theme panel");

        let system = host.control(ID_RADIO_THEME_SYSTEM);
        let light = host.control(ID_RADIO_THEME_LIGHT);
        let dark = host.control(ID_RADIO_THEME_DARK);
        let backdrop = host.control(ID_CHECK_THEME_BACKDROP);

        assert_eq!(
            host.next_tab_item(host.start()),
            system,
            "Tab does not reach the first radio (the STATIC before it is not a Tab target)"
        );
        assert_eq!(
            host.next_tab_item(system),
            backdrop,
            "Tab skips across the radio group to the render effects check box"
        );

        assert_eq!(
            host.next_group_item(system),
            light,
            "the arrow key does not move to the next radio"
        );
        assert_eq!(
            host.next_group_item(light),
            dark,
            "the arrow key does not move to the next radio"
        );
        assert_eq!(
            host.next_group_item(dark),
            system,
            "the group does not wrap from its end to its start (it extends to the render effects \
             label)"
        );

        // Every non-radio is one control per group. **A STATIC also becomes a member of a group**
        // (`GetNextDlgGroupItem` does not look at `WS_TABSTOP`), so unless it is closed, the arrow
        // keys land on the description text (#1697).
        let animations = host.control(ID_CHECK_THEME_ANIMATIONS);
        assert_eq!(
            host.next_group_item(animations),
            animations,
            "the group of a render effects check box extends to the neighbor"
        );
        assert_eq!(
            host.next_group_item(backdrop),
            backdrop,
            "the group of a render effects check box extends to the neighbor"
        );
    }

    /// The presence of the check maps to the saved value, and **the resolving side reads that saved
    /// value as it is** (the same shape as #1420 / #1375).
    ///
    /// If the panel wrote a spelling of its own such as `"on"`, the resolving side
    /// (`ThemeConfig::*_allowed`) would fall to "unknown = auto", so a cleared check would come
    /// back on the next start. This is bound by a round trip.
    #[test]
    fn the_written_value_is_the_effective_value() {
        for checked in [true, false] {
            let config = ThemeConfig {
                backdrop: effect_value(checked).to_string(),
                animations: effect_value(checked).to_string(),
                ..Default::default()
            };
            assert_eq!(
                config.backdrop_allowed(),
                checked,
                "the check {checked} must round-trip to backdrop"
            );
            assert_eq!(
                config.animations_allowed(),
                checked,
                "the check {checked} must round-trip to animations"
            );
        }
    }

    /// The controls do not overlap vertically and fit above the button area (the same shape as
    /// #867 / #1375).
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        let rows = [
            ("theme label", MODE_LABEL),
            ("System", MODE_SYSTEM),
            ("Light", MODE_LIGHT),
            ("Dark", MODE_DARK),
            ("effects label", EFFECTS_LABEL),
            ("translucent backgrounds", EFFECTS_BACKDROP),
            ("animations", EFFECTS_ANIMATIONS),
            ("effects description", EFFECTS_DESC),
        ];
        for pair in rows.windows(2) {
            let (upper_name, upper) = pair[0];
            let (lower_name, lower) = pair[1];
            assert!(
                upper.1 + upper.3 <= lower.1,
                "{upper_name} (y={}..{}) cuts into {lower_name} (y={})",
                upper.1,
                upper.1 + upper.3,
                lower.1
            );
        }

        let bottom = EFFECTS_DESC.1 + EFFECTS_DESC.3;
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} sticks past the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }
}
