//! 幅に収まらないファイル名を「拡張子を残した中間省略」へ詰める（#1470）。
//!
//! Win32 の `DrawTextW` には中間省略のフラグが無い（`DT_PATH_ELLIPSIS` は `\` 区切りの
//! パス専用で、裸のファイル名には効かない）。そこで描く前に文字列そのものを組み立てる。
//!
//! 幅の実測は呼び出し側から `measure` として注入する。ここに GDI を持ち込むと
//! 「収まるまで語幹を削る」規則そのものをテストできなくなるため、このモジュールは
//! Win32 非依存の純ロジックに保つ。

use crate::domain::file_name::split_stem_ext;

/// 省略記号。`DT_END_ELLIPSIS` が使うものと同じ U+2026。
const ELLIPSIS: &str = "…";

/// `name` が `max_width` に収まらないとき、`語幹…拡張子` の形へ詰めて返す。
///
/// `None` は「中間省略を使わない」＝呼び出し側は元の名前をそのまま `DT_END_ELLIPSIS` で
/// 描け、という意味。次のいずれかで `None` になる:
///
/// - そもそも収まる（詰める必要がない）
/// - 拡張子が無い（`noext` / `.gitignore` / `trailing.`）——残すものが無い
/// - `…拡張子` だけで使える幅の**半分を超える**。`report.2026年度上半期の集計` のような
///   「長い拡張子もどき」で語幹が丸ごと消えるのを防ぐ。文字数の閾値ではなく幅で見るのは、
///   同じ文字数でも全角と半角で占める幅が倍違うため。
/// - 語幹を 1 文字も残せない——`…拡張子` だけを見せるより末尾省略の方が手掛かりになる
///
/// `measure` は描画に使う DC・フォントでの論理幅を返すこと。切る位置は `char` 境界なので
/// サロゲートペアは割らないが、結合文字列（ZWJ で繋いだ絵文字など）は分かれ得る。
pub fn fit_with_extension(
    name: &str,
    max_width: i32,
    measure: impl Fn(&str) -> i32,
) -> Option<String> {
    if max_width <= 0 || measure(name) <= max_width {
        return None;
    }
    let (stem, ext) = split_stem_ext(name);
    if ext.is_empty() {
        return None;
    }

    let tail = format!("{ELLIPSIS}{ext}");
    if measure(&tail) * 2 > max_width {
        return None;
    }

    // 残せる語幹の文字数を二分探索する。`lo` は必ず収まり（`tail` は幅の半分以下）、
    // `hi` は必ず収まらない（`name` 自体が収まらない以上、省略記号を足した全長も収まらない）
    // という不変条件で挟む。
    let stem_chars: Vec<char> = stem.chars().collect();
    let mut lo = 0usize;
    let mut hi = stem_chars.len();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if measure(&join(&stem_chars[..mid], &tail)) <= max_width {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return None;
    }
    Some(join(&stem_chars[..lo], &tail))
}

/// 語幹の先頭 `head` に `…拡張子` を繋ぐ。
fn join(head: &[char], tail: &str) -> String {
    let mut s: String = head.iter().collect();
    s.push_str(tail);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 幅の代わりに `char` 数を返す擬似メジャー（等幅 1 文字 = 1）。
    fn mono(s: &str) -> i32 {
        s.chars().count() as i32
    }

    /// 全角を 2 として数える擬似メジャー。幅と文字数がずれる系の検証に使う。
    fn proportional(s: &str) -> i32 {
        s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
    }

    #[test]
    fn a_name_that_fits_is_left_alone() {
        assert_eq!(fit_with_extension("report.txt", 10, mono), None);
        assert_eq!(fit_with_extension("report.txt", 100, mono), None);
    }

    #[test]
    fn a_long_name_keeps_the_whole_extension() {
        // 収まらない → `語幹…拡張子` で拡張子は 1 文字も欠けない。
        let fitted = fit_with_extension("very-long-report-name.txt", 12, mono).unwrap();
        assert!(fitted.ends_with(".txt"), "拡張子が残っていない: {fitted}");
        assert!(fitted.contains(ELLIPSIS), "省略記号が無い: {fitted}");
        assert!(
            fitted.starts_with("very"),
            "語幹の先頭が残っていない: {fitted}"
        );
        assert_eq!(mono(&fitted), 12, "使える幅を使い切っていない: {fitted}");
    }

    #[test]
    fn the_result_never_exceeds_the_width() {
        // 二分探索の上界が緩むと 1 文字はみ出す。幅ちょうどまでは許して超過は許さない。
        for w in 6..40 {
            let fitted = fit_with_extension("a-fairly-long-document-name.docx", w, mono);
            if let Some(s) = fitted {
                assert!(mono(&s) <= w, "幅 {w} を超えた: {s}");
            }
        }
    }

    #[test]
    fn a_name_without_an_extension_falls_back() {
        // 残す拡張子が無いので末尾省略へ倒す（フォルダー名や `README` はここ）。
        assert_eq!(
            fit_with_extension("a-very-long-name-without-ext", 8, mono),
            None
        );
        // 先頭ドットは拡張子ではない（`domain::file_name` の規則をそのまま使う）。
        assert_eq!(fit_with_extension(".gitignore-very-long", 8, mono), None);
        // 末尾ドットも拡張子ではない。
        assert_eq!(fit_with_extension("very-long-trailing.", 8, mono), None);
    }

    #[test]
    fn an_extension_that_eats_half_the_width_falls_back() {
        // 「最後のドット以降」が長いだけの名前。`….2026summary` は幅 20 に**入る**（13）が
        // 半分を超えるので使わない——詰めると語幹が `monthly…` まで削れ、末尾省略
        // （`monthly-report.202…`）より手掛かりが減る。
        //
        // 幅 26 なら拡張子は半分以下なので、今度は中間省略が選ばれる（門番が
        // 「そもそも入らない」だけの判定に退化していないことの裏取り）。
        assert_eq!(
            fit_with_extension("monthly-report.2026summary", 20, mono),
            None
        );
        assert_eq!(
            fit_with_extension("monthly-report-of-something.2026summary", 26, mono).as_deref(),
            Some("monthly-repor….2026summary"),
        );
    }

    #[test]
    fn too_narrow_falls_back() {
        assert_eq!(fit_with_extension("report.txt", 0, mono), None);
        assert_eq!(fit_with_extension("report.txt", -5, mono), None);
        // 幅 5 は `….txt` でちょうど埋まる＝拡張子が半分を超える。
        assert_eq!(fit_with_extension("report.txt", 5, mono), None);
    }

    #[test]
    fn no_room_for_even_one_stem_char_falls_back() {
        // 拡張子は幅の半分に収まるのに、語幹の 1 文字目が入らない——半分の門番を通り抜けた先の
        // 保険。等幅・全角 2 倍のような線形なメジャーでは起きないので、1 文字が極端に広い
        // メジャーで作る（GDI の実測は線形とは限らない）。
        let wide_stem = |s: &str| -> i32 {
            s.chars()
                .map(|c| if c.is_ascii() || c == '…' { 1 } else { 100 })
                .sum()
        };
        assert_eq!(fit_with_extension("🐢🐢.txt", 10, wide_stem), None);
    }

    #[test]
    fn multibyte_names_are_cut_on_char_boundaries() {
        // 全角の語幹。幅で二分探索するので、文字数ではなく幅で切れる。
        let fitted =
            fit_with_extension("とても長い日本語のファイル名.txt", 16, proportional).unwrap();
        assert!(fitted.ends_with(".txt"), "拡張子が残っていない: {fitted}");
        assert!(
            fitted.starts_with("とても"),
            "語幹の先頭が残っていない: {fitted}"
        );
        assert!(proportional(&fitted) <= 16, "幅を超えた: {fitted}");
    }

    #[test]
    fn surrogate_pairs_are_not_split() {
        // 𝄞（U+1D11E）は UTF-16 で 2 コード単位。`char` 単位で切るので割れない。
        let name = "𝄞𝄞𝄞𝄞𝄞𝄞𝄞𝄞.mid";
        let fitted = fit_with_extension(name, 10, mono).unwrap();
        assert!(fitted.ends_with(".mid"));
        assert!(
            fitted
                .chars()
                .all(|c| c == '𝄞' || c == '…' || ".mid".contains(c)),
            "文字が壊れている: {fitted}"
        );
    }

    #[test]
    fn the_extension_is_the_last_dot_only() {
        // `archive.tar.gz` の拡張子は `.gz`。`.tar` は語幹側なので省略され得る。
        let fitted = fit_with_extension("archive-of-something.tar.gz", 12, mono).unwrap();
        assert!(fitted.ends_with(".gz"), "{fitted}");
        assert!(!fitted.ends_with(".tar.gz"), "{fitted}");
    }
}
