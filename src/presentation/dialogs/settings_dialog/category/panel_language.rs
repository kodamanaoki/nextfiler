use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_X, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_LANG_LABEL: i32 = 301;
pub const ID_LANG_COMBO: i32 = 300;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The panel of the Language category. It holds the language selection combo box.
pub struct LanguagePanel {
    container: HWND,
    combo: HWND,
    /// The tag of each combo row, in row order.
    tags: Vec<String>,
    /// The row to compare the selection with: the one selected when the panel opened, or after a
    /// save the one that was saved. Returning to the language of the running app after a save
    /// therefore writes it explicitly.
    initial_row: Cell<usize>,
}

/// The row of the language the application is showing.
///
/// It is looked up from the tag of the loaded catalog rather than from `config.language`: a value
/// such as `ja-JP` shows the `ja` catalog, and a language with no catalog (`it`) shows English, so
/// the raw setting would select the wrong row. Without a match it is the English row.
fn row_of_language(tags: &[String], current: Option<&str>) -> usize {
    let row_of = |tag: &str| tags.iter().position(|candidate| candidate == tag);
    current
        .and_then(row_of)
        .or_else(|| row_of("en"))
        .unwrap_or(0)
}

/// What to write into `config.language` for the selected row, `None` to leave it alone.
///
/// An unchanged selection writes nothing. The row only says which catalog is showing, not what is
/// configured: writing it back would turn `ja-JP` into `ja`, `it` into `en`, and an unset language,
/// which follows Windows, into a fixed one, just by pressing OK.
fn language_to_save(tags: &[String], initial_row: usize, selected_row: isize) -> Option<&str> {
    let selected_row = usize::try_from(selected_row).ok()?;
    if selected_row == initial_row {
        return None;
    }
    tags.get(selected_row).map(String::as_str)
}

// The rectangles of the controls (96 DPI, `(x, y, width, height)`). `create` and `reposition` both
// look at these constants.
const LANG_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 12, 80, 20);
const LANG_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 36, 200, 200);

/// Creates the controls of the Language panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    _config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-language-label"))
        .rect(LANG_LABEL.0, LANG_LABEL.1, LANG_LABEL.2, LANG_LABEL.3)
        .id(ID_LANG_LABEL)
        .build()?;

    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(LANG_COMBO.0, LANG_COMBO.1, LANG_COMBO.2, LANG_COMBO.3)
        .id(ID_LANG_COMBO)
        .build()?;

    let languages = crate::infrastructure::i18n::available_languages();
    for language in &languages {
        let name: Vec<u16> = language
            .name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(name.as_ptr() as isize)),
            );
        }
    }
    let tags: Vec<String> = languages.into_iter().map(|language| language.tag).collect();
    let current = crate::infrastructure::i18n::current_language_code();
    let initial_row = row_of_language(&tags, current.as_deref());
    unsafe {
        SendMessageW(
            combo,
            CB_SETCURSEL,
            Some(WPARAM(initial_row)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &[ID_LANG_LABEL, ID_LANG_COMBO], h_font);

    Ok(Box::new(LanguagePanel {
        container: parent,
        combo,
        tags,
        initial_row: Cell::new(initial_row),
    }))
}

impl SettingsPanel for LanguagePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        let selected_row =
            unsafe { SendMessageW(self.combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        if let Some(tag) = language_to_save(&self.tags, self.initial_row.get(), selected_row) {
            config.language = Some(tag.to_string());
        }
    }

    /// The saved language is the one to compare with from now on (Apply keeps the dialog open,
    /// #3003): going back to the language of the running app writes it explicitly.
    fn after_save(&self, _saved: &Config) {
        let selected_row =
            unsafe { SendMessageW(self.combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        if let Ok(row) = usize::try_from(selected_row) {
            self.initial_row.set(row);
        }
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            if let Ok(label) = GetDlgItem(Some(self.container), ID_LANG_LABEL) {
                let _ = SetWindowPos(
                    label,
                    None,
                    s(LANG_LABEL.0, dpi),
                    s(LANG_LABEL.1, dpi),
                    s(LANG_LABEL.2, dpi),
                    s(LANG_LABEL.3, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.combo,
                None,
                s(LANG_COMBO.0, dpi),
                s(LANG_COMBO.1, dpi),
                s(LANG_COMBO.2, dpi),
                s(LANG_COMBO.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &[ID_LANG_LABEL, ID_LANG_COMBO], font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_line_fits_in_every_catalog("settings-language-label", LANG_LABEL.2, 0);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            LANG_LABEL,
            (LANG_COMBO.0, LANG_COMBO.1, LANG_COMBO.2, 24),
        ]);
    }

    const CB_GETLBTEXT: u32 = 0x0148;

    fn row_text(combo: HWND, row: usize) -> String {
        let mut buffer = [0u16; 64];
        let length = unsafe {
            SendMessageW(
                combo,
                CB_GETLBTEXT,
                Some(WPARAM(row)),
                Some(LPARAM(buffer.as_mut_ptr() as isize)),
            )
            .0
        };
        String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
    }

    /// The real panel, because the row-to-tag correspondence exists only in the control: it fails
    /// if `write_to_config` stops writing, and if the rows are reordered against `tags`, which would
    /// save another language than the one chosen. (`CBS_SORT` keeps `English` / `日本語` in tag
    /// order, so that form shows only once a catalog's name sorts apart from its tag.)
    ///
    /// `panel_owned_keys_match_what_panels_write` cannot see this, since an untouched panel writes
    /// nothing.
    #[test]
    fn the_panel_saves_the_tag_of_the_row_it_shows() {
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("the Language panel should be created");
        let combo = host.control(ID_LANG_COMBO);
        let languages = crate::infrastructure::i18n::available_languages();
        assert!(languages.len() >= 2, "{languages:?}");

        let initial =
            unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        let mut untouched = Config {
            language: Some("ja-JP".to_string()),
            ..Config::default()
        };
        panel.write_to_config(&mut untouched);
        assert_eq!(untouched.language.as_deref(), Some("ja-JP"));

        for (row, language) in languages.iter().enumerate() {
            assert_eq!(row_text(combo, row), language.name, "row {row}");
            if isize::try_from(row).ok() == Some(initial) {
                continue;
            }
            unsafe {
                SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(row)), Some(LPARAM(0)));
            }
            let mut config = Config::default();
            panel.write_to_config(&mut config);
            assert_eq!(config.language.as_deref(), Some(language.tag.as_str()));
        }
    }

    /// After Apply the saved language is the baseline, so selecting the language the dialog opened
    /// with writes it instead of leaving the applied one in the file.
    #[test]
    fn returning_to_the_opened_language_after_apply_writes_it() {
        let host = PanelHost::visible();
        let panel = create(host.container(), HFONT::default(), 96, &Config::default())
            .expect("the Language panel should be created");
        let combo = host.control(ID_LANG_COMBO);
        let languages = crate::infrastructure::i18n::available_languages();
        assert!(languages.len() >= 2, "{languages:?}");
        let select = |row: usize| unsafe {
            SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(row)), Some(LPARAM(0)));
        };
        let initial =
            unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        let initial = usize::try_from(initial).unwrap();
        let other = if initial == 0 { 1 } else { 0 };

        select(other);
        let mut written = Config::default();
        panel.write_to_config(&mut written);
        assert_eq!(
            written.language.as_deref(),
            Some(languages[other].tag.as_str())
        );
        panel.after_save(&written);

        select(initial);
        let mut reverted = Config::default();
        panel.write_to_config(&mut reverted);
        assert_eq!(
            reverted.language.as_deref(),
            Some(languages[initial].tag.as_str())
        );
    }

    fn tags() -> Vec<String> {
        ["de", "en", "ja", "zh-CN"].map(String::from).to_vec()
    }

    #[test]
    fn the_row_is_the_language_being_shown() {
        let tags = tags();
        assert_eq!(row_of_language(&tags, Some("ja")), 2);
        assert_eq!(row_of_language(&tags, Some("zh-CN")), 3);
    }

    #[test]
    fn without_a_match_the_row_is_english() {
        let tags = tags();
        assert_eq!(row_of_language(&tags, None), 1);
        assert_eq!(row_of_language(&tags, Some("it")), 1);
    }

    /// Pressing OK does not rewrite `ja-JP`, `it` or an unset language (the row they show is only
    /// the catalog they reached).
    #[test]
    fn an_unchanged_selection_writes_nothing() {
        assert_eq!(language_to_save(&tags(), 2, 2), None);
    }

    #[test]
    fn a_changed_selection_writes_the_whole_tag() {
        assert_eq!(language_to_save(&tags(), 2, 1), Some("en"));
        assert_eq!(language_to_save(&tags(), 2, 3), Some("zh-CN"));
    }

    /// `CB_GETCURSEL` returns `CB_ERR` (-1) with no selection, and a row past the end has no tag.
    #[test]
    fn no_selection_writes_nothing() {
        assert_eq!(language_to_save(&tags(), 2, -1), None);
        assert_eq!(language_to_save(&tags(), 2, 4), None);
    }
}
