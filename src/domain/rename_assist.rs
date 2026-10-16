//! 単体リネームダイアログの補助（#2676）——名前の整形と、現在名の部分の切り出し。
//!
//! どれも**入力欄に今ある文字列**（または開いた時点の名前）を受けて新しい文字列を返すだけで、
//! FS には触れない。拡張子の分け方は [`split_name`]——一括リネームと同じ [`split_stem_ext`] に、
//! 「拡張子」側に空白があれば拡張子と見なさない例外を 1 つ足したもの（フォルダーも区別しない）。
//!
//! 整形はどれも**語幹だけ**に効き、拡張子は残す。結果の語幹が空になるなら変えない
//! （`(2).txt` の「コピー除去」で `.txt` が残るより、何もしないほうが予測しやすい）。

use crate::domain::file_name::split_stem_ext;

/// 現在名のどの部分を貼り付けるか（あふw の ALT+F / ALT+W / ALT+E）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePart {
    /// 名前全体。
    Whole,
    /// 拡張子以外（語幹）。
    Stem,
    /// 拡張子のみ。**ドットを含めない**（`txt`）。
    Extension,
}

/// `original` の `part` を返す。拡張子が無い名前の [`NamePart::Extension`] は空。
pub fn name_part(original: &str, part: NamePart) -> &str {
    let (stem, ext) = split_name(original);
    match part {
        NamePart::Whole => original,
        NamePart::Stem => stem,
        NamePart::Extension => ext.strip_prefix('.').unwrap_or(ext),
    }
}

/// 複製・衝突回避で付いた語尾（` - コピー` / ` - Copy` / ` (2)` / `~1`）を取り除く。
/// 変わらなければ `None`。
///
/// 重なった語尾（`a - コピー - コピー (2)`）は取り切れるまで繰り返す。` (N)` と `~N` の番号は
/// 1〜3 桁に限る——`報告書 (2023)` の年号まで取ると、整形のつもりで名前の意味を消す。
pub fn strip_copy_suffix(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let mut current = stem;
        while let Some(next) = strip_one_copy_suffix(current) {
            if next.is_empty() {
                break;
            }
            current = next;
        }
        current.to_string()
    })
}

/// 語幹の先頭の数字（全角を含む）と、その直後の区切り（空白・`_`・`-`・`.`）を取り除く。
/// 先頭が数字でなければ・取ると空になるなら `None`。
pub fn strip_leading_digits(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let rest = stem.trim_start_matches(is_digit);
        if rest.len() == stem.len() {
            return stem.to_string();
        }
        rest.trim_start_matches(is_separator).to_string()
    })
}

/// 語幹の末尾の数字（全角を含む）と、その直前の区切りを取り除く。
/// 末尾が数字でなければ・取ると空になるなら `None`。
pub fn strip_trailing_digits(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let rest = stem.trim_end_matches(is_digit);
        if rest.len() == stem.len() {
            return stem.to_string();
        }
        rest.trim_end_matches(is_separator).to_string()
    })
}

/// `name` を（語幹, 拡張子）へ分ける。補助のすべて（整形・貼り付け・挿入位置）がこれを引く。
///
/// [`split_stem_ext`] は最後の `.` 以降を無条件に拡張子とするので、`v1.0 - コピー`（ドットを
/// 含むフォルダーの複製）が語幹 `v1`・拡張子 `.0 - コピー` に割れ、語尾の除去が何もしなくなる。
/// **「拡張子」に空白が含まれるならそれは拡張子ではない**として名前全体を語幹に戻す——複製や
/// 衝突回避の語尾は必ず空白で始まり、実在の拡張子は空白を持たない。
pub fn split_name(name: &str) -> (&str, &str) {
    let (stem, ext) = split_stem_ext(name);
    if ext.chars().any(char::is_whitespace) {
        (name, "")
    } else {
        (stem, ext)
    }
}

/// 挿入する範囲（UTF-16 単位の `(start, end)`）。`selection` は入力欄の現在の選択。
///
/// `pristine`（開いてからまだ入力欄が編集されていない）で**全体が選ばれているときは置き換えず、
/// 語幹の末尾へ挿す**。ダイアログは名前を全選択して開くので、素直に選択を置き換えると
/// 「開いてすぐ日付を挿入」で名前が丸ごと消える。利用者が自分で全選択したとき（`pristine` が偽）
/// とキャレット・部分選択は、選択をそのまま置き換える。
pub fn insertion_range(text: &str, selection: (usize, usize), pristine: bool) -> (usize, usize) {
    let (start, end) = (selection.0.min(selection.1), selection.0.max(selection.1));
    let len = utf16_len(text);
    if pristine && len > 0 && start == 0 && end >= len {
        let stem_end = utf16_len(split_name(text).0);
        return (stem_end, stem_end);
    }
    (start.min(len), end.min(len))
}

/// 語幹へ `f` を当てて拡張子を戻す。変わらない・語幹が空になるなら `None`。
fn map_stem(name: &str, f: impl FnOnce(&str) -> String) -> Option<String> {
    let (stem, ext) = split_name(name);
    let new_stem = f(stem);
    if new_stem.is_empty() || new_stem == stem {
        return None;
    }
    Some(format!("{new_stem}{ext}"))
}

/// 語尾を 1 つだけ取る。取れなければ `None`。
fn strip_one_copy_suffix(stem: &str) -> Option<&str> {
    const COPY_MARKERS: [&str; 2] = [" - コピー", " - Copy"];
    if let Some(rest) = strip_numbered(stem, " (", ")") {
        return Some(rest);
    }
    if let Some(rest) = COPY_MARKERS
        .iter()
        .find_map(|marker| stem.strip_suffix(marker))
    {
        return Some(rest);
    }
    strip_numbered(stem, "~", "")
}

/// `{open}N{close}` で終わっていれば、その手前を返す（N は 1〜3 桁の ASCII 数字）。
fn strip_numbered<'a>(stem: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let body = stem.strip_suffix(close)?;
    let digits = body.len() - body.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if !(1..=3).contains(&digits) {
        return None;
    }
    body[..body.len() - digits].strip_suffix(open)
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

fn is_separator(c: char) -> bool {
    matches!(c, ' ' | '　' | '_' | '-' | '.')
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_explorer_and_nextfiler_copy_suffixes() {
        let cases = [
            ("report - コピー.txt", "report.txt"),
            ("report - コピー (2).txt", "report.txt"),
            ("report - Copy (12).txt", "report.txt"),
            ("report (3).txt", "report.txt"),
            ("report~1.txt", "report.txt"),
            ("report - コピー - コピー.txt", "report.txt"),
            ("New Folder (2)", "New Folder"),
            // ドットを含むフォルダーの複製（「拡張子」に空白があれば名前全体が語幹）。
            ("v1.0 - コピー", "v1.0"),
            ("My.Project (2)", "My.Project"),
            ("node.js - Copy", "node.js"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                strip_copy_suffix(input).as_deref(),
                Some(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn keeps_parenthesized_years_and_plain_names() {
        assert_eq!(strip_copy_suffix("報告書 (2023).txt"), None);
        assert_eq!(strip_copy_suffix("plain.txt"), None);
        assert_eq!(strip_copy_suffix("a(2).txt"), None);
        assert_eq!(strip_copy_suffix("a~1234.txt"), None);
    }

    #[test]
    fn strip_never_empties_the_name() {
        assert_eq!(strip_copy_suffix(" (2).txt"), None);
        assert_eq!(strip_leading_digits("2024.txt"), None);
        assert_eq!(strip_trailing_digits("2024.txt"), None);
        // 途中で空になる手前で止まる。
        assert_eq!(
            strip_copy_suffix(" - コピー (2).txt").as_deref(),
            Some(" - コピー.txt")
        );
    }

    #[test]
    fn digits_strip_takes_adjacent_separators_and_keeps_extension() {
        assert_eq!(
            strip_leading_digits("001_photo.jpg").as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(
            strip_leading_digits("０１ - 曲.mp3").as_deref(),
            Some("曲.mp3")
        );
        assert_eq!(
            strip_trailing_digits("photo_001.jpg").as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(strip_trailing_digits("IMG 12").as_deref(), Some("IMG"));
        assert_eq!(strip_leading_digits("photo1.jpg"), None);
        assert_eq!(strip_trailing_digits("1photo.jpg"), None);
        // 拡張子の数字（`.mp3` の 3）は語幹ではないので触らない。
        assert_eq!(strip_trailing_digits("song.mp3"), None);
        // 空白を含む「拡張子」は拡張子ではない。
        assert_eq!(
            strip_trailing_digits("Photos.2024 12").as_deref(),
            Some("Photos.2024")
        );
    }

    #[test]
    fn name_part_variants() {
        assert_eq!(name_part("a.txt", NamePart::Whole), "a.txt");
        assert_eq!(name_part("a.txt", NamePart::Stem), "a");
        assert_eq!(name_part("a.txt", NamePart::Extension), "txt");
        assert_eq!(name_part("archive.tar.gz", NamePart::Extension), "gz");
        assert_eq!(name_part("noext", NamePart::Extension), "");
        assert_eq!(name_part(".gitignore", NamePart::Stem), ".gitignore");
        assert_eq!(name_part(".gitignore", NamePart::Extension), "");
        assert_eq!(name_part("v1.0 - コピー", NamePart::Stem), "v1.0 - コピー");
        assert_eq!(name_part("v1.0 - コピー", NamePart::Extension), "");
    }

    #[test]
    fn whole_selection_inserts_at_stem_end_only_while_pristine() {
        // 開いた直後の全選択は語幹の末尾へ。逆向きの選択も同じ。
        assert_eq!(insertion_range("report.txt", (0, 10), true), (6, 6));
        assert_eq!(insertion_range("report.txt", (10, 0), true), (6, 6));
        assert_eq!(insertion_range("noext", (0, 5), true), (5, 5));
        assert_eq!(insertion_range("v1.0 - コピー", (0, 10), true), (10, 10));
        // 利用者が編集した後の全選択は、ふつうの選択どおり置き換える。
        assert_eq!(insertion_range("report.txt", (0, 10), false), (0, 10));
        // キャレットと部分選択はそのまま。
        assert_eq!(insertion_range("report.txt", (3, 3), true), (3, 3));
        assert_eq!(insertion_range("report.txt", (0, 6), true), (0, 6));
        // 空の入力欄はキャレット 0。
        assert_eq!(insertion_range("", (0, 0), true), (0, 0));
        // UTF-16 単位で数える（サロゲートペアは 2）。
        assert_eq!(insertion_range("𠮷.txt", (0, 6), true), (2, 2));
    }
}
