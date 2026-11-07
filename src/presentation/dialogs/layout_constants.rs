/// Client-area width of a standard dialog (at 96 DPI).
pub const DIALOG_WIDTH: i32 = 400;

/// Margin between the top of the button area and the top of the buttons (at 96 DPI).
pub const BUTTON_AREA_TOP_MARGIN: i32 = 12;

/// The base DPI of Windows (the value at 100% scaling).
pub const BASE_DPI: u32 = 96;

/// Line pitch of a static label (at 96 DPI). Measured at 144 DPI: 30px (calibrated in
/// `panel_editor`).
///
/// A label that may wrap takes a height that is an integer multiple of this value. If too little is
/// reserved, **the overflowing lines are silently cut off below the frame** — no error, no
/// warning, and nobody notices until they see it on a real machine.
pub const LABEL_LINE_H: i32 = 20;

/// Rough width of one half-width character (at 96 DPI, in px).
///
/// A **conservative** value taken from measurements of the dialog font. The exact glyph width is
/// only available from `GetTextExtentPoint32W`, but layout constants are `const` and cannot
/// measure — so this serves as the estimate that lets a test pin down "nothing is cut off".
const HALF_WIDTH_PX: i32 = 7;

/// **Estimated number of rows** when `text` is poured into a label of width `width_px` (at 96 DPI).
///
/// Non-ASCII characters are counted as full-width (two half-width characters). The row count
/// needed differs between Japanese and English, which is the typical form of this kind of accident
/// (a heading becomes two rows in ja only). A fixed label is better measured with
/// [`assert_label_fits_in_every_catalog`].
pub fn estimated_label_rows(text: &str, width_px: i32) -> i32 {
    let units: i32 = text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    let needed_px = units * HALF_WIDTH_PX;
    // A fractional remainder counts as one row (round up).
    (needed_px + width_px - 1) / width_px.max(1)
}

/// Reads the value of `key` from the `.ftl` of `locale` **as it is** (test only).
///
/// `i18n::tr` is not used because it holds only one locale for the whole process. The height of a
/// label needs a different number of rows **per language**, so both must be measured, but if a test
/// calls `i18n::init` to switch the locale, the other tests running in parallel get dragged along
/// and read a different language (the same kind of accident as #1663). This reads the catalog file
/// directly.
///
/// The value may go on in lines indented below `key =`; they are joined by a line break. A select
/// expression is not supported: it has no one text to measure, so the lookup panics and a stale value
/// is never measured silently.
#[cfg(test)]
pub(crate) fn ftl_message(locale: &str, key: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/i18n")
        .join(locale)
        .join("nextfiler.ftl");
    let catalog = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let head = format!("{key} =");
    let mut lines = catalog.lines().skip_while(|line| {
        line.strip_prefix(&head)
            .is_none_or(|rest| !rest.is_empty() && !rest.starts_with(' '))
    });
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("{key} is not in the {locale} catalog"));
    let parts: Vec<&str> = std::iter::once(first[head.len()..].trim())
        .filter(|part| !part.is_empty())
        .chain(
            lines
                .take_while(|line| line.starts_with(' ') && !line.trim_start().starts_with('.'))
                .map(str::trim),
        )
        .collect();
    let value = parts.join("\n");
    assert!(
        !value.is_empty() && !value.contains("->"),
        "{key} in the {locale} catalog has no one text to measure"
    );
    value
}

#[cfg(test)]
use crate::presentation::dialogs::dialog_helper::scale_to_dpi;

/// Every locale that has a catalog under `assets/i18n` (test only).
///
/// It lists the directory instead of naming the locales, so a test built on it also covers a
/// catalog added later.
#[cfg(test)]
pub(crate) fn catalog_locales() -> Vec<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/i18n");
    let mut locales: Vec<String> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", root.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.join("nextfiler.ftl").is_file())
        .map(|path| {
            path.file_name()
                .expect("a catalog directory has a name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    locales.sort();
    assert!(
        !locales.is_empty(),
        "no catalogs found under {}",
        root.display()
    );
    locales
}

/// What `DrawTextW` reports for a text (test only).
#[cfg(test)]
struct MeasuredText {
    width: i32,
    height: i32,
    /// The face that was selected, for the failure message.
    face: String,
}

/// Measures `text` with `font` (test only). `width_px` is the wrapping width with `DT_WORDBREAK`
/// and is ignored with `DT_SINGLELINE`.
///
/// [`estimated_label_rows`] approximates with an average character width and does not wrap anything;
/// this asks `DrawTextW`, which is what the static control draws with.
#[cfg(test)]
fn measure_text(
    font: windows::Win32::Graphics::Gdi::HFONT,
    text: &str,
    width_px: i32,
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) -> MeasuredText {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DT_CALCRECT, DeleteDC, GetTextFaceW, SelectObject,
    };

    use crate::presentation::text_draw::draw_text;

    let mut rect = RECT {
        right: width_px,
        ..Default::default()
    };
    let mut face = [0u16; 64];
    unsafe {
        let hdc = CreateCompatibleDC(None);
        let previous = SelectObject(hdc, font.into());
        draw_text(hdc, text, &mut rect, format | DT_CALCRECT);
        GetTextFaceW(hdc, Some(&mut face));
        SelectObject(hdc, previous);
        let _ = DeleteDC(hdc);
    }
    let end = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    MeasuredText {
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
        face: String::from_utf16_lossy(&face[..end]),
    }
}

/// The face of the system menu font (test only).
#[cfg(test)]
fn menu_font_face() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        SystemParametersInfoW,
    };

    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            Some(&mut metrics as *mut _ as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .expect("the non-client metrics");
    let face = metrics.lfMenuFont.lfFaceName;
    let end = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    String::from_utf16_lossy(&face[..end])
}

/// Panics unless the one-line message `key` fits a label of `width` × `height` (at 96 DPI) in every
/// catalog, at each common DPI, with both fonts the settings dialog uses (test only).
///
/// Lines past the bottom of a static control are cut off without any error, and the wrapping shifts
/// with the rounding of the scaled font, so one language at one DPI proves little.
///
/// The dialog opens with the UI font (`create_menu_font`: the menu face, capped at 11 pt) and moves
/// to `create_dialog_font` only after a DPI change. The first is measured at its cap, the largest
/// it can be, rather than through `create_menu_font`: that starts from a system metric, which a test
/// process with another DPI awareness may read differently from the app.
///
/// `Meiryo UI` is measured as well, whatever the machine's menu font is. It needs the most of the
/// menu faces measured for #2984, so the labels are sized for it and the result of this check does
/// not depend on the host's setting.
#[cfg(test)]
pub(crate) fn assert_label_fits_in_every_catalog(key: &str, width: i32, height: i32) {
    assert_label_with_samples_fits_in_every_catalog(key, &[], width, height);
}

/// Like [`assert_label_fits_in_every_catalog`], but each `{ $name }` listed in `samples` is
/// replaced with its text first, for a message whose placeable is long (test only).
#[cfg(test)]
pub(crate) fn assert_label_with_samples_fits_in_every_catalog(
    key: &str,
    samples: &[(&str, &str)],
    width: i32,
    height: i32,
) {
    use windows::Win32::Graphics::Gdi::DT_WORDBREAK;

    for_every_catalog_font(key, samples, |locale, dpi, text, font| {
        let measured = measure_text(font, text, scale_to_dpi(width, dpi), DT_WORDBREAK);
        let available = scale_to_dpi(height, dpi);
        assert!(
            measured.height <= available,
            "{key} in {locale} at {dpi} DPI with {} needs {} px of height but has {available} px: \
             {text}",
            measured.face,
            measured.height,
        );
        // A word that cannot be broken is not wrapped: it runs past the right edge and is cut off.
        let available_width = scale_to_dpi(width, dpi);
        assert!(
            measured.width <= available_width,
            "{key} in {locale} at {dpi} DPI with {} needs {} px of width but has {available_width} \
             px: {text}",
            measured.face,
            measured.width,
        );
    });
}

/// The space a check box or a radio button takes for its glyph and the gap after it (at 96 DPI).
#[cfg(test)]
const CHECK_GLYPH_W: i32 = 17;

/// The margin a push button keeps on each side of its text (at 96 DPI).
#[cfg(test)]
const BUTTON_TEXT_MARGIN: i32 = 6;

/// The space a combo box takes for its arrow and the margins around its text (at 96 DPI).
#[cfg(test)]
const COMBO_CHROME_W: i32 = 23;

/// Panics unless the message `key` fits one line of a check box or radio button `width` wide (test
/// only). Without `BS_MULTILINE` a button does not wrap: the end of the text is cut off.
#[cfg(test)]
pub(crate) fn assert_check_fits_in_every_catalog(key: &str, width: i32) {
    assert_line_fits_in_every_catalog(key, width, CHECK_GLYPH_W);
}

/// Panics unless the message `key` fits a `BS_MULTILINE` check box of `width` × `height` (test only).
#[cfg(test)]
pub(crate) fn assert_wrapping_check_fits_in_every_catalog(key: &str, width: i32, height: i32) {
    assert_label_fits_in_every_catalog(key, width - CHECK_GLYPH_W, height);
}

/// Panics unless the message `key` fits a push button `width` wide (test only). A push button
/// centers a text that is too long, so it loses both ends.
#[cfg(test)]
pub(crate) fn assert_button_fits_in_every_catalog(key: &str, width: i32) {
    assert_line_fits_in_every_catalog(key, width, BUTTON_TEXT_MARGIN * 2);
}

/// Panics unless the message `key` fits the closed face of a combo box `width` wide (test only).
#[cfg(test)]
pub(crate) fn assert_combo_item_fits_in_every_catalog(key: &str, width: i32) {
    assert_line_fits_in_every_catalog(key, width, COMBO_CHROME_W);
}

/// Panics unless the message `key` fits on one line of `width`, of which `chrome` belongs to the
/// control (test only).
#[cfg(test)]
pub(crate) fn assert_line_fits_in_every_catalog(key: &str, width: i32, chrome: i32) {
    use windows::Win32::Graphics::Gdi::DT_SINGLELINE;

    for_every_catalog_font(key, &[], |locale, dpi, text, font| {
        let measured = measure_text(font, text, 0, DT_SINGLELINE);
        let needed = measured.width + scale_to_dpi(chrome, dpi);
        let available = scale_to_dpi(width, dpi);
        assert!(
            needed <= available,
            "{key} in {locale} at {dpi} DPI with {} needs {needed} px of width but has {available} \
             px: {text}",
            measured.face,
        );
    });
}

/// Replaces each Fluent placeable such as `{ $default }` with four digits (test only).
///
/// This assumes the placeable carries a number: the raw `{ $name }` is longer than the number the
/// dialog fills in, so measuring it as it is would ask for room that is never used, and four digits
/// is as wide as the numbers these messages carry. A placeable that carries a string (a path, a
/// name, a version) must be given a realistic value through the `samples` of
/// [`assert_label_with_samples_fits_in_every_catalog`] instead.
#[cfg(test)]
fn fill_placeables(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // The catalogs write a placeable both ways, with and without the spaces.
    while let Some(start) = rest.find("{ $").into_iter().chain(rest.find("{$")).min() {
        out.push_str(&rest[..start]);
        match rest[start..].find('}') {
            Some(end) => {
                out.push_str("9999");
                rest = &rest[start + end + 1..];
            }
            None => {
                rest = &rest[start..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Calls `check` with the message `key` of every catalog, at each common DPI, with each font the
/// settings dialog can use (test only). See [`assert_label_fits_in_every_catalog`] for why these.
///
/// A `{ $name }` listed in `samples` is replaced with its text; the rest become four digits.
#[cfg(test)]
fn for_every_catalog_font(
    key: &str,
    samples: &[(&str, &str)],
    mut check: impl FnMut(&str, u32, &str, windows::Win32::Graphics::Gdi::HFONT),
) {
    use windows::Win32::Graphics::Gdi::DeleteObject;

    use crate::presentation::dialogs::dialog_helper::DialogHelper;
    use crate::presentation::theme::{TextStyle, typography};

    let menu_face = menu_font_face();
    for locale in catalog_locales() {
        let mut text = ftl_message(&locale, key);
        for (name, sample) in samples {
            text = text
                .replace(&format!("{{ ${name} }}"), sample)
                .replace(&format!("{{${name}}}"), sample);
        }
        let text = fill_placeables(&text);
        for dpi in [96, 120, 144, 192] {
            let fonts = [
                typography::create_font(TextStyle::Body, dpi, Some(&menu_face), Some(11)),
                typography::create_font(TextStyle::Body, dpi, Some("Meiryo UI"), Some(11)),
                DialogHelper::create_dialog_font(dpi).expect("the dialog font"),
            ];
            for font in fonts {
                check(&locale, dpi, &text, font);
                unsafe {
                    let _ = DeleteObject(font.into());
                }
            }
        }
    }
}

#[test]
fn ftl_message_joins_the_lines_of_a_value() {
    let value = ftl_message("en", "confirmation-overwrite-message");
    assert_eq!(value.lines().count(), 2, "{value}");
    assert!(value.contains("{$name}"), "{value}");
}

/// A select expression has no one text, wherever the catalog starts it: on the line of the key
/// here, which the lookup used to return as the literal `{ $count ->`.
#[test]
#[should_panic(expected = "no one text to measure")]
fn ftl_message_refuses_a_select_expression() {
    ftl_message("de", "confirmation-delete-multiple");
}

#[test]
fn fill_placeables_fills_both_spellings() {
    assert_eq!(fill_placeables("a { $n } b {$m} c"), "a 9999 b 9999 c");
    assert_eq!(fill_placeables("{$m}{ $n }"), "99999999");
    assert_eq!(fill_placeables("no placeable"), "no placeable");
}

/// Panics if two of `rects` (`(x, y, width, height)`, at 96 DPI) overlap in both directions (test
/// only). A control moved down to make room for a taller one is easy to leave on top of the next.
#[cfg(test)]
pub(crate) fn assert_controls_do_not_overlap(rects: &[(i32, i32, i32, i32)]) {
    for (i, a) in rects.iter().enumerate() {
        for b in &rects[i + 1..] {
            let x_overlap = a.0 < b.0 + b.2 && b.0 < a.0 + a.2;
            let y_overlap = a.1 < b.1 + b.3 && b.1 < a.1 + a.3;
            assert!(!(x_overlap && y_overlap), "{a:?} overlaps {b:?}");
        }
    }
}
