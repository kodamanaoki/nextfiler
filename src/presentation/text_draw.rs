//! A common wrapper for `DrawTextW` (#1073).
//!
//! windows-rs's `DrawTextW` passes the slice's head pointer and length straight to Win32. An empty
//! `Vec<u16>` / `&mut [u16]` has as its head pointer a dangling pointer that involves no
//! allocation (`align_of::<u16>()` = 2), so even with length 0 it causes an access violation
//! inside USER32. The exception escapes the window procedure and becomes `0xC000041D`
//! (FATAL_USER_CALLBACK_EXCEPTION), and the whole process dies without leaving a panic message.
//!
//! Drawing an empty string is a no-op by nature, so the call itself is skipped here to cut off the
//! accident. If every drawing site wrote its own `is_empty()`, missed guards would recur, so
//! this module is the only place that calls `DrawTextW` directly (sites that pass a single glyph
//! as an array literal cannot be empty and are out of scope).

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DrawTextW, GetTextMetricsW,
    HDC, TEXTMETRICW,
};

/// Draws `text` into `rect` with `format` (`DT_*`). For an empty string it does nothing and leaves
/// `rect` unchanged.
///
/// The return value is the same as `DrawTextW` (the height for `DT_CALCRECT`, etc.). 0 if nothing
/// was drawn.
///
/// # Safety
/// `hdc` must be a valid DC with the drawing font already selected.
pub unsafe fn draw_text(hdc: HDC, text: &str, rect: &mut RECT, format: DRAW_TEXT_FORMAT) -> i32 {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe { draw_text_wide(hdc, &mut wide, rect, format) }
}

/// The UTF-16 buffer version of [`draw_text`]. Callers that already hold UTF-16 use it to avoid
/// converting again. For an empty slice it does nothing and leaves `rect` unchanged.
///
/// # Safety
/// `hdc` must be a valid DC with the drawing font already selected.
pub unsafe fn draw_text_wide(
    hdc: HDC,
    text: &mut [u16],
    rect: &mut RECT,
    format: DRAW_TEXT_FORMAT,
) -> i32 {
    if text.is_empty() {
        return 0;
    }
    unsafe { DrawTextW(hdc, text, rect, format) }
}

/// The width (px) needed to draw `text` on a single line with the font selected in `hdc`. 0 for an
/// empty string.
///
/// It is measured with `DT_CALCRECT` of `DrawTextW`, not `GetTextExtentPoint32W`. Unless **the
/// measuring side and the drawing side are the same function**, a rounding off by just 1px makes
/// `DT_END_ELLIPSIS` act at draw time, and the end of a string assembled to fit the width exactly
/// is eaten by "…" (in the middle ellipsis of the name column, #1470, the extension that was meant
/// to be kept disappears here).
///
/// # Safety
/// `hdc` must be a valid DC with the drawing font already selected.
pub unsafe fn measure_width(hdc: HDC, text: &str) -> i32 {
    // `DT_CALCRECT` + `DT_SINGLELINE` ignores the width of the input rectangle and writes back the
    // required width, so the caller need not prepare a wide rectangle beforehand.
    let mut rect = RECT::default();
    unsafe {
        draw_text(
            hdc,
            text,
            &mut rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
    }
    rect.right - rect.left
}

/// The height (px) needed to draw one line with the font selected in `hdc`.
///
/// The grid's label frame and cell height (#1624) are **derived from this value** — a height that
/// is just a 96 DPI base constant multiplied by the DPI disagrees with the line height as soon as
/// the type ramp (Body 14px in #670) or the user-specified font changes, and the text is cut
/// vertically at the bottom of the frame.
///
/// It is decided this way by measurement (`line_height_matches_the_spacing_drawn_text_uses` pins
/// it):
///
/// - The line advance of `DrawTextW` is **`tmHeight`, and does not include `tmExternalLeading`**.
///   The single-line height of `DT_CALCRECT` equals `tmHeight`, and the wrapped height is an
///   integer multiple of it (2 lines = `tmHeight * 2` for a font whose `tmExternalLeading` is 2).
/// - A line that drops to another face (`Yu Gothic UI`) through font linking, such as Japanese,
///   also keeps the line height of the selected font (a Japanese line is also 19px with
///   `Segoe UI Variable Text` 14px), so one measurement of the base font is enough.
///
/// # Safety
/// `hdc` must be a valid DC with the target font already selected.
pub unsafe fn line_height(hdc: HDC) -> i32 {
    let mut tm = TEXTMETRICW::default();
    if unsafe { GetTextMetricsW(hdc, &mut tm) }.as_bool() {
        tm.tmHeight.max(1)
    } else {
        // A DC that cannot be queried is practically impossible, but returning 0 would crush the
        // label frame and break the cell height.
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DT_WORDBREAK, DeleteDC};

    fn calc_format() -> DRAW_TEXT_FORMAT {
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX
    }

    /// An empty string returns 0 without calling `DrawTextW` and does not touch the rectangle
    /// (preventing a recurrence of #1073). The old implementation passed the dangling pointer of
    /// an empty `Vec<u16>` to Win32 here.
    #[test]
    fn empty_text_is_not_drawn() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 0,
            };
            assert_eq!(draw_text(hdc, "", &mut rect, calc_format()), 0);
            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (0, 0, 100, 0),
                "an empty string does not rewrite the rectangle"
            );
            let _ = DeleteDC(hdc);
        }
    }

    /// If it is not empty, it delegates to `DrawTextW` as before (`DT_CALCRECT` fills in the
    /// height).
    #[test]
    fn non_empty_text_is_delegated() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 1000,
                bottom: 0,
            };
            assert!(draw_text(hdc, "NextFiler", &mut rect, calc_format()) > 0);
            assert!(rect.bottom > rect.top, "DT_CALCRECT returns a height");
            let _ = DeleteDC(hdc);
        }
    }

    /// The buffer version also rejects an empty slice in the same way.
    #[test]
    fn empty_wide_buffer_is_not_drawn() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 0,
            };
            let mut empty: Vec<u16> = Vec::new();
            assert_eq!(draw_text_wide(hdc, &mut empty, &mut rect, calc_format()), 0);
            assert_eq!(rect.bottom, 0);
            let _ = DeleteDC(hdc);
        }
    }

    /// The line height matches "the height `DrawTextW` actually uses for one line" (#1624).
    ///
    /// The label frame is built from this value, so if it drifts from the actual line advance, a
    /// line that should have fit in the frame is cut vertically at the bottom (there really is a
    /// font where adding `tmExternalLeading` is 2px off the height of `DT_CALCRECT` — the default
    /// font of this test's DC is one). After checking the match on a single-line height, it goes on
    /// to confirm that **the height of the wrapped multiple lines is an integer multiple of it**
    /// (a match on one line alone would pass even an implementation that stacks lines with a
    /// different line spacing).
    #[test]
    fn line_height_matches_the_spacing_drawn_text_uses() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let lh = line_height(hdc);
            assert!(lh > 0, "the line height was not obtained");

            let mut single = RECT {
                left: 0,
                top: 0,
                right: 1000,
                bottom: 0,
            };
            draw_text(hdc, "Mg", &mut single, calc_format());
            assert_eq!(
                single.bottom - single.top,
                lh,
                "does not match the single-line height"
            );

            // Measure at a width that wraps to 2 or more lines (use a string that breaks at a
            // space).
            let width = measure_width(hdc, "MMMM MMMM") / 2;
            let mut wrapped = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 0,
            };
            draw_text(
                hdc,
                "MMMM MMMM",
                &mut wrapped,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            let h = wrapped.bottom - wrapped.top;
            assert!(h > lh, "did not wrap (width {width}, height {h})");
            assert_eq!(
                h % lh,
                0,
                "the wrapped height {h} is not an integer multiple of the line height {lh}"
            );
            let _ = DeleteDC(hdc);
        }
    }

    /// The width measurement does not depend on "how wide the input rectangle is" (#1470).
    ///
    /// With an implementation where `DT_CALCRECT` caps at the input width, the value measured from
    /// `RECT::default()` (width 0) would always be 0, and the binary search of the middle ellipsis
    /// would fall to the side of "nothing fits whatever is put in".
    #[test]
    fn measure_width_does_not_depend_on_the_input_rect() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let one = measure_width(hdc, "M");
            let many = measure_width(hdc, "MMMMMMMMMM");
            assert!(one > 0, "could not measure from a rectangle of width 0");
            assert!(
                many > one,
                "does not widen with the number of characters: {one} / {many}"
            );
            assert_eq!(measure_width(hdc, ""), 0, "an empty string is 0");
            let _ = DeleteDC(hdc);
        }
    }
}
