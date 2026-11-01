//! Pure functions that map the match range of an incremental search (a byte range in the original
//! `name`) to a byte range in the string that is actually drawn (#1469 M2).
//!
//! The range returned by
//! [`crate::application::incremental_matcher::IncrementalMatcher::match_span`] holds byte positions
//! in `ItemRoles::name` (the real name). Drawing uses a string that has gone through two
//! conversions:
//!
//! 1. [`crate::domain::suspicious_name::display_safe`] expands Bidi control characters into
//!    `<U+XXXX>` ([`display_span`])
//! 2. The middle ellipsis used when the name does not fit the width
//!    ([`crate::presentation::text_ellipsis::fit_with_extension`]) trims the stem
//!    ([`fitted_span`])
//!
//! When neither conversion applies, they return the identity mapping (`Some(span)` as it is).

use std::ops::Range;

use crate::domain::suspicious_name::display_safe;

/// Maps the range to a byte range in the string after it has passed through [`display_safe`].
///
/// If `name` and `display` are identical (most cases), this is the identity. When they differ (a
/// name containing Bidi control characters), it walks `name` one `char` at a time, and for a
/// replaced character it advances the position on the `display` side by the length of the
/// replacement spelling (`<U+XXXX>`). If an end of `span` is not on a char boundary of `name` (the
/// caller's precondition is broken), it returns `None`.
pub(super) fn display_span(name: &str, display: &str, span: Range<usize>) -> Option<Range<usize>> {
    if name == display {
        return Some(span);
    }
    let mut name_pos = 0usize;
    let mut disp_pos = 0usize;
    let mut start = None;
    let mut end = None;
    for ch in name.chars() {
        if name_pos == span.start {
            start = Some(disp_pos);
        }
        if name_pos == span.end {
            end = Some(disp_pos);
        }
        let mut buf = [0u8; 4];
        let ch_str = ch.encode_utf8(&mut buf);
        disp_pos += display_safe(ch_str).len();
        name_pos += ch.len_utf8();
    }
    if name_pos == span.start {
        start = Some(disp_pos);
    }
    if name_pos == span.end {
        end = Some(disp_pos);
    }
    match (start, end) {
        (Some(s), Some(e)) => Some(s..e),
        _ => None,
    }
}

/// Maps the range to a byte range in the string after the middle ellipsis (`fitted`).
///
/// If `fitted` is `None` (nothing was elided), this is the identity. When it is `Some`, `fitted`
/// has the form: the first N characters of the stem of `display` + `"…"` + the extension (the
/// same spelling as `ext` at the end of `display`)
/// ([`crate::presentation::text_ellipsis::fit_with_extension`]).
///
/// - If `span` fits in the range of the "remaining head of the stem", it is the identity (the byte
///   positions are shared).
/// - If `span` straddles that range, it is cut at the point where it crosses (up to just before
///   the ellipsis).
/// - If `span` lies entirely within the extension part of `display`, it is mapped to the extension
///   part (the tail) of `fitted`, keeping the offset.
/// - Otherwise (it covers only the middle of the stem that the elision removed), `None`.
pub(super) fn fitted_span(
    display: &str,
    fitted: Option<&str>,
    span: Range<usize>,
) -> Option<Range<usize>> {
    let Some(fitted) = fitted else {
        return Some(span);
    };
    if span.end > display.len() {
        return None;
    }
    const ELLIPSIS: &str = "…";
    let (_, ext) = crate::domain::file_name::split_stem_ext(display);
    if ext.is_empty() {
        // `fit_with_extension` does not middle-elide a name without an extension, so this should
        // not be reached.
        return None;
    }
    let ext_start = display.len() - ext.len();
    let head_len = fitted.len().checked_sub(ext.len() + ELLIPSIS.len())?;

    if span.end <= head_len {
        return Some(span);
    }
    if span.start < head_len {
        return Some(span.start..head_len);
    }
    if span.start >= ext_start {
        let tail_start = fitted.len() - ext.len();
        let offset_start = span.start - ext_start;
        let offset_end = span.end - ext_start;
        return Some(tail_start + offset_start..tail_start + offset_end);
    }
    None
}

/// Composes [`display_span`] and [`fitted_span`] and maps a range in the original `name` to a byte
/// range in the string `drawn` that is actually drawn, in one step. `drawn` is either
/// `display_safe(name)` itself or that string middle-elided further (the drawing side does not
/// need to say which it passed — it is told apart automatically by whether it equals `display`).
pub(super) fn drawn_span(name: &str, drawn: &str, span: Range<usize>) -> Option<Range<usize>> {
    let display = display_safe(name);
    let mapped = display_span(name, &display, span)?;
    let fitted = if drawn == display.as_ref() {
        None
    } else {
        Some(drawn)
    };
    fitted_span(&display, fitted, mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_is_identity_without_display_change() {
        assert_eq!(display_span("report.txt", "report.txt", 2..6), Some(2..6));
    }

    #[test]
    fn span_maps_through_display_safe() {
        // "a\u{202E}bc.txt" -> the display is "a<U+202E>bc.txt". "bc" is 4..6 in name, but in the
        // display it shifts back by the amount the control character is expanded into an 8-byte
        // spelling.
        let name = "a\u{202E}bc.txt";
        let display = display_safe(name);
        assert_eq!(display.as_ref(), "a<U+202E>bc.txt");
        // The "bc" range in name ('a' = 1 byte, U+202E = 3 bytes; b is 4, c is 5, the end is 6).
        assert_eq!(&name[4..6], "bc");
        let mapped = display_span(name, &display, 4..6).expect("map succeeds");
        assert_ne!(
            mapped,
            4..6,
            "must be shifted by the expansion of the control character"
        );
        assert_eq!(&display[mapped.clone()], "bc");
    }

    #[test]
    fn span_is_clipped_at_ellipsis() {
        // A range that straddles the stem is cut at the end of the head.
        let display = "very-long-report-name.txt";
        let fitted = crate::presentation::text_ellipsis::fit_with_extension(display, 12, |s| {
            s.chars().count() as i32
        })
        .unwrap();
        // fitted has a form like "very…name.txt" (the first 4 characters of the stem + … + .txt =
        // 12).
        let head_len = fitted.len() - ".txt".len() - "…".len();
        // The "long-report" part is around 4..15 of display and gets cut across the head.
        let span = 0..15;
        let mapped = fitted_span(display, Some(&fitted), span).expect("clips");
        assert_eq!(mapped, 0..head_len);
    }

    #[test]
    fn span_in_extension_maps_to_tail() {
        let display = "very-long-report-name.txt";
        let fitted = crate::presentation::text_ellipsis::fit_with_extension(display, 12, |s| {
            s.chars().count() as i32
        })
        .unwrap();
        let ext_start = display.len() - ".txt".len();
        // The whole ".txt" in display is the match range.
        let span = ext_start..display.len();
        let mapped = fitted_span(display, Some(&fitted), span).expect("maps into tail");
        assert_eq!(&fitted[mapped], ".txt");
    }

    #[test]
    fn span_hidden_by_ellipsis_is_none() {
        let display = "very-long-report-name.txt";
        let fitted = crate::presentation::text_ellipsis::fit_with_extension(display, 12, |s| {
            s.chars().count() as i32
        })
        .unwrap();
        let head_len = fitted.len() - ".txt".len() - "…".len();
        let ext_start = display.len() - ".txt".len();
        // A range that covers only the part after the head and before the extension (the part the
        // elision removed completely).
        assert!(
            head_len < ext_start,
            "test precondition: a removed part exists"
        );
        let span = head_len + 1..ext_start - 1;
        assert!(
            span.start < span.end,
            "test precondition: a non-empty interval"
        );
        assert_eq!(fitted_span(display, Some(&fitted), span), None);
    }

    #[test]
    fn fitted_span_is_identity_without_fitting() {
        assert_eq!(fitted_span("report.txt", None, 2..6), Some(2..6));
    }
}
