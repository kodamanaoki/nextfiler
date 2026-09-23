//! コピー/移動から除外するパターン（`*.tmp;node_modules/`、#1406）。
//!
//! `;` 区切りの複数要素を OR で判定する点は [`NameMatcher`](crate::domain::name_matcher)
//! のマスクと同じだが、こちらは要素ごとに「フォルダーだけに一致」を末尾 `/`（または `\`）で
//! 指定できる——`node_modules/` は同名のファイルを除外しないが、`*.tmp` はファイルにも
//! フォルダーにも一致する（`*.tmp` という名前のフォルダーも除ける）。
//!
//! ワイルドカードの読み方自体は一括リネーム・フィルター・検索と共通の
//! [`wildcard_to_regex`] に委ねる（アプリ全体で 1 つに保つ）。
//!
//! 照合は**名前 1 段**だけ（パスの階層は書けない）。転送では
//! [`SubtreeFilter::Exclude`](crate::domain::file_system::SubtreeFilter::Exclude) として
//! [`TransferSource::subtree`](crate::domain::file_system::TransferSource::subtree) に載り、
//! 展開は `flatten_descend::expand_excluded` が行う。検索の `exclude:` トークン（#1400）も
//! この型を値の解析に使える形にしてある。

use regex::RegexBuilder;

/// 除外パターンの解析に失敗した理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExcludePatternError {
    /// 要素の中に区切り文字（`/` や `\`）が、末尾の「フォルダー限定」指定以外の位置にある。
    /// 除外パターンは名前 1 段だけを表し、パスの階層を指定する形には対応しない。
    PathSeparator(String),
}

/// 除外パターンの 1 要素。
#[derive(Clone, Debug)]
struct ExcludeElement {
    /// 元の綴り（trim 済み、フォルダー限定の末尾区切りを含む）。比較・表示用。
    source: String,
    /// 全体一致の正規表現（大小文字無視）。
    regex: regex::Regex,
    /// 末尾 `/` または `\` を剥がして作った要素か（フォルダーにだけ一致）。
    dir_only: bool,
}

impl PartialEq for ExcludeElement {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source && self.dir_only == other.dir_only
    }
}

/// 除外パターン（`;` 区切りの複数要素、#1406）。
#[derive(Clone, Debug, PartialEq)]
pub struct ExcludePatterns {
    elements: Vec<ExcludeElement>,
    /// 入力の原文（trim 済み）。履歴保存と表示用。
    source: String,
}

impl ExcludePatterns {
    /// 生の入力から除外パターンを組み立てる。
    ///
    /// `;` 区切りの各要素は前後の空白を trim し、空要素は無視する。全要素が空、または入力が
    /// 空白のみなら `Ok(None)`。
    ///
    /// 要素の末尾が `/` または `\` 1 個なら、それを剥がした残りが「フォルダーだけに一致」する
    /// 名前になる。末尾に区切りが無ければファイル・フォルダー両方に一致する。剥がした後の
    /// 残りに区切り文字が含まれる（`a/b` のように途中に区切りがある）、または残りが空
    /// （`/` 単独）なら [`ExcludePatternError::PathSeparator`] を返す——除外パターンは名前
    /// 1 段だけを表す。
    pub fn parse(input: &str) -> Result<Option<Self>, ExcludePatternError> {
        let source = input.trim().to_string();
        let mut elements = Vec::new();
        for raw in source.split(';') {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let (body, dir_only) = match raw.strip_suffix(['/', '\\']) {
                Some(body) => (body, true),
                None => (raw, false),
            };
            if body.is_empty() || body.contains(['/', '\\']) {
                return Err(ExcludePatternError::PathSeparator(raw.to_string()));
            }
            let (pattern, _) = crate::domain::wildcard::wildcard_to_regex(body);
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(true)
                .build()
                // wildcard_to_regex は常にコンパイル可能な正規表現を返す
                // （リテラルは regex::escape 済み、文字集合は試験コンパイル済み）。
                .expect("wildcard_to_regex must produce a compilable pattern");
            elements.push(ExcludeElement {
                source: raw.to_string(),
                regex,
                dir_only,
            });
        }
        if elements.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self { elements, source }))
    }

    /// `name` がこの除外パターンのいずれかに一致するか。フォルダー限定の要素は `is_dir` が
    /// 真のときだけ効く。
    pub fn excludes(&self, name: &str, is_dir: bool) -> bool {
        self.elements
            .iter()
            .any(|e| (!e.dir_only || is_dir) && e.regex.is_match(name))
    }

    /// 入力の原文（trim 済み）。履歴保存と表示用。
    pub fn source(&self) -> &str {
        &self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_slash_matches_dirs_only() {
        let p = ExcludePatterns::parse("node_modules/").unwrap().unwrap();
        assert!(p.excludes("node_modules", true));
        assert!(!p.excludes("node_modules", false));
    }

    #[test]
    fn plain_pattern_matches_both() {
        let p = ExcludePatterns::parse("*.tmp").unwrap().unwrap();
        assert!(p.excludes("a.tmp", false));
        assert!(p.excludes("a.tmp", true));
        assert!(!p.excludes("a.txt", false));
    }

    #[test]
    fn semicolon_separates() {
        let p = ExcludePatterns::parse("*.tmp;node_modules/")
            .unwrap()
            .unwrap();
        assert!(p.excludes("a.tmp", false));
        assert!(p.excludes("node_modules", true));
        assert!(!p.excludes("node_modules", false));
        assert!(!p.excludes("other", false));
    }

    #[test]
    fn case_insensitive() {
        let p = ExcludePatterns::parse("*.TMP").unwrap().unwrap();
        assert!(p.excludes("a.tmp", false));
        let p = ExcludePatterns::parse("Node_Modules/").unwrap().unwrap();
        assert!(p.excludes("node_modules", true));
    }

    #[test]
    fn inner_separator_is_error() {
        assert_eq!(
            ExcludePatterns::parse("a/b"),
            Err(ExcludePatternError::PathSeparator("a/b".to_string()))
        );
        assert_eq!(
            ExcludePatterns::parse("/x"),
            Err(ExcludePatternError::PathSeparator("/x".to_string()))
        );
        assert_eq!(
            ExcludePatterns::parse("/"),
            Err(ExcludePatternError::PathSeparator("/".to_string()))
        );
    }

    #[test]
    fn empty_is_none() {
        assert_eq!(ExcludePatterns::parse(""), Ok(None));
        assert_eq!(ExcludePatterns::parse(" ; "), Ok(None));
    }

    #[test]
    fn backslash_trailing_is_dir_only() {
        let p = ExcludePatterns::parse("build\\").unwrap().unwrap();
        assert!(p.excludes("build", true));
        assert!(!p.excludes("build", false));
    }
}
