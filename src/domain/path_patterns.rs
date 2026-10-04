//! 場所を指すワイルドカードパターン（`\\server\*`・`Z:\*`・`C:\work`）の照合（#1375 / #1471）。
//!
//! 自動更新の除外（`[watch] excludes`, #1375）とプレビューの自動読み込みの除外
//! （`[preview] excludes`, #1471）が共用する。**同じ `\\server\share` が監視とプレビューで
//! 違う範囲を指すと、利用者は片方の効き方からもう片方を推測できない**ので、正規化と遡り方は
//! ここ 1 か所に置く（元は `WatchTuning` が持っていたものをそのまま移した）。
//!
//! ワイルドカードの読み方自体は [`wildcard_to_regex`] に委ねる（アプリ全体で 1 つ）。

use crate::domain::wildcard::wildcard_to_regex;
use regex::Regex;
use std::path::Path;

/// 照合に使う正規形（パターン側・パス側の両方に掛ける）。
///
/// - 前後の空白を落とし、小文字化する（Windows のパスは大文字小文字を区別しない）。
/// - **末尾の区切りを落とす。** `Path::parent()` で祖先を遡ると、ルートだけは区切り付きで
///   返る（`\\server\share\deep` の親は `\\server\share\`、`C:\work` の親は `C:\`）。
///   落とさないと、利用者が自然に書く `\\server\share` がその共有の配下に当たらない
///   ——**サーバーを丸ごと外したつもりで外れていない**、という最も痛い外し方をする。
fn normalize_for_match(text: &str) -> String {
    text.trim()
        .trim_end_matches(['\\', '/'])
        .trim()
        .to_lowercase()
}

/// 場所を指すパターンの集合。
#[derive(Debug, Clone, Default)]
pub struct PathPatterns {
    /// 正規化済み原文（trim + 小文字化、空要素を除いたもの）。
    ///
    /// [`regexes`](Self::regexes) と 1 対 1 で、[`PartialEq`] はこちらで比べる。[`Regex`] は
    /// 等価比較を持たないため、コンパイル結果ではなく**入力**を同一性の根拠にする。
    patterns: Vec<String>,
    /// `patterns` を全体一致の正規表現へコンパイルしたもの。照合相手のパスも小文字化して使う。
    regexes: Vec<Regex>,
}

impl PartialEq for PathPatterns {
    fn eq(&self, other: &Self) -> bool {
        self.patterns == other.patterns
    }
}

impl Eq for PathPatterns {}

impl PathPatterns {
    /// 生のパターン列から組む。空白だけの要素は捨てる。
    pub fn new<S: AsRef<str>>(raw: &[S]) -> Self {
        let patterns: Vec<String> = raw
            .iter()
            .map(|p| normalize_for_match(p.as_ref()))
            .filter(|p| !p.is_empty())
            .collect();
        // `wildcard_to_regex` は不正な文字集合をリテラルへ倒すので `Regex::new` は事実上
        // 失敗しないが、万一失敗したパターンは「一致しない」側へ落とす。
        let regexes = patterns
            .iter()
            .filter_map(|p| Regex::new(&wildcard_to_regex(p).0).ok())
            .collect();
        Self { patterns, regexes }
    }

    /// パターンが 1 つも無いか。
    pub fn is_empty(&self) -> bool {
        self.regexes.is_empty()
    }

    /// `path` 自身か、その祖先のどれかがパターンに一致するか。
    ///
    /// **パターンはフォルダーを指し、そのフォルダー自身と配下すべてに当たる。** `path` 自身から
    /// 根まで遡って照合するので、`\\server\share` と 1 行書けば配下のどこにでも当たる。
    /// `path` 自身にも当たるので、`C:\work\*.log` のようにファイルを直接指す書き方も効く。
    ///
    /// UNC はサーバー名だけでは遡り切れない（`\\server\share` が根）ため、サーバー単位で
    /// 指すときは `\\server\*` と書く（このパターンはパス自身に直接一致する）。
    ///
    /// 照合は小文字化した文字列同士で行う（Windows のパスは大文字小文字を区別しない）。
    /// 対を成さないサロゲートを含む名前は `to_string_lossy` で置換文字になるが、ここが決めるのは
    /// 「触るかどうか」だけで同一性の判定ではないため、#1563 の照合キーとは扱いが違う。
    pub fn matches_at_or_under(&self, path: &Path) -> bool {
        if self.regexes.is_empty() {
            return false;
        }
        let mut current = Some(path);
        while let Some(p) = current {
            // 区切り付きと区切り無しの**両方**で照合する。ルートの表し方が経路で変わるため、
            // どちらか一方だけでは自然な書き方が外れる:
            //
            // - 区切り無しだけ … `Z:\*`（ドライブ丸ごと）がドライブルート自身に当たらない。
            // - 区切り付きだけ … `\\server\share` が配下に当たらない（`Path::parent()` は
            //   ルートを `\\server\share\` と区切り付きで返す）。
            let raw = p.to_string_lossy().trim().to_lowercase();
            let trimmed = normalize_for_match(&raw);
            if self
                .regexes
                .iter()
                .any(|re| re.is_match(&raw) || re.is_match(&trimmed))
            {
                return true;
            }
            current = p.parent();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(raw: &[&str]) -> PathPatterns {
        PathPatterns::new(raw)
    }

    /// 共有を指すパターンは、`Path::parent()` が区切り付きで返すルート（`\\server\share\`）を
    /// 経由しても配下に当たる。末尾の区切りを落とさないと、サーバーを外したつもりで外れない。
    #[test]
    fn a_share_pattern_covers_its_subtree() {
        let p = patterns(&[r"\\server\share"]);
        assert!(p.matches_at_or_under(Path::new(r"\\server\share\deep\a.txt")));
        assert!(!p.matches_at_or_under(Path::new(r"\\server\other\a.txt")));
    }

    /// `Z:\*` はドライブのルート自身（区切り付きでしか表せない）にも当たる。
    #[test]
    fn a_drive_pattern_covers_the_root_itself() {
        let p = patterns(&[r"Z:\*"]);
        assert!(p.matches_at_or_under(Path::new(r"Z:\")));
        assert!(!p.matches_at_or_under(Path::new(r"C:\")));
    }

    /// 大文字小文字・前後の空白・末尾の区切りは同一性にも照合にも効かない。空要素は捨てる。
    #[test]
    fn spelling_variants_are_normalized() {
        assert_eq!(patterns(&[r" C:\Work\ "]), patterns(&[r"c:\work"]));
        assert!(patterns(&["", "  "]).is_empty());
        assert!(patterns(&[r"C:\WORK"]).matches_at_or_under(Path::new(r"c:\work\x")));
    }
}
