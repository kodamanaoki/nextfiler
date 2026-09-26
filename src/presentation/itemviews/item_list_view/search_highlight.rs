//! インクリメンタルサーチの一致範囲（元の `name` 上のバイト範囲）を、実際に描く文字列上の
//! バイト範囲へ写す純関数（#1469 M2）。
//!
//! [`crate::application::incremental_matcher::IncrementalMatcher::match_span`] が返す範囲は
//! `ItemRoles::name`（実名）のバイト位置。描画は 2 段の変換を経た文字列を使う——
//!
//! 1. [`crate::domain::suspicious_name::display_safe`] が Bidi 制御文字を `<U+XXXX>` へ開く
//!    （[`display_span`]）
//! 2. 幅に収まらないときの中間省略（[`crate::presentation::text_ellipsis::fit_with_extension`]）
//!    が語幹を削る（[`fitted_span`]）
//!
//! どちらも該当する変換が無ければ恒等写像（`Some(span)` をそのまま）を返す。

use std::ops::Range;

use crate::domain::suspicious_name::display_safe;

/// [`display_safe`] を通した後の文字列上のバイト範囲へ写す。
///
/// `name` と `display` が同一（大半のケース）なら恒等。異なるとき（Bidi 制御文字を含む名前）は
/// `name` を `char` ごとに歩き、置換された文字は `display` 側で置換後の綴り（`<U+XXXX>`）ぶん
/// 位置を進める。`span` の端が `name` の char 境界に無い（呼び出し元の前提が崩れている）場合は
/// `None`。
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

/// 中間省略後の文字列（`fitted`）上のバイト範囲へ写す。
///
/// `fitted` が `None`（省略していない）なら恒等。`Some` のとき、`fitted` は
/// `display` の語幹先頭 N 文字 + `"…"` + 拡張子（`display` 末尾の `ext` と同じ綴り）の形
/// （[`crate::presentation::text_ellipsis::fit_with_extension`]）。
///
/// - `span` が「残った語幹先頭」の範囲に収まるなら恒等（byte 位置は共有）。
/// - `span` がその範囲を跨いで切れているなら、跨いだ地点で切る（省略記号の手前まで）。
/// - `span` が `display` の拡張子部分に完全に収まっているなら、`fitted` の拡張子部分（末尾）
///   へオフセットを保って写す。
/// - それ以外（省略で消えた語幹の途中だけに掛かる）は `None`。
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
        // `fit_with_extension` は拡張子が無い名前を中間省略しないので、ここへは来ないはず。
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

/// [`display_span`] と [`fitted_span`] を合成し、元の `name` 上の範囲を実際に描く文字列
/// `drawn` 上のバイト範囲へ 1 段で写す。`drawn` は `display_safe(name)` そのもの、または
/// それをさらに中間省略したもののどちらか（描画側がどちらを渡したか区別する必要はない——
/// `display` と一致するかどうかで自動的に判別する）。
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
        // "a\u{202E}bc.txt" -> 表示は "a<U+202E>bc.txt"。"bc" は name 上で 4..6 だが、
        // 表示では制御文字が 8 バイトの綴りへ開かれるぶん後ろへずれる。
        let name = "a\u{202E}bc.txt";
        let display = display_safe(name);
        assert_eq!(display.as_ref(), "a<U+202E>bc.txt");
        // name 上の "bc" 範囲（'a'=1 byte, U+202E=3 bytes、b は 4, c は 5, 終端 6）。
        assert_eq!(&name[4..6], "bc");
        let mapped = display_span(name, &display, 4..6).expect("map succeeds");
        assert_ne!(mapped, 4..6, "制御文字の開きぶんずれていなければならない");
        assert_eq!(&display[mapped.clone()], "bc");
    }

    #[test]
    fn span_is_clipped_at_ellipsis() {
        // 語幹を跨いで切れた範囲は head 末尾で切る。
        let display = "very-long-report-name.txt";
        let fitted = crate::presentation::text_ellipsis::fit_with_extension(display, 12, |s| {
            s.chars().count() as i32
        })
        .unwrap();
        // fitted は "very…name.txt" のような形（語幹の先頭 4 文字 + … + .txt = 12）。
        let head_len = fitted.len() - ".txt".len() - "…".len();
        // "long-report" 部分は display の 4..15 あたりで、head を跨いで切れる。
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
        // display 上の ".txt" 全体が一致範囲。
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
        // head の後・拡張子の前だけに掛かる範囲（省略で完全に消えた部分）。
        assert!(head_len < ext_start, "テスト前提: 消えた部分が存在する");
        let span = head_len + 1..ext_start - 1;
        assert!(span.start < span.end, "テスト前提: 非空区間");
        assert_eq!(fitted_span(display, Some(&fitted), span), None);
    }

    #[test]
    fn fitted_span_is_identity_without_fitting() {
        assert_eq!(fitted_span("report.txt", None, 2..6), Some(2..6));
    }
}
