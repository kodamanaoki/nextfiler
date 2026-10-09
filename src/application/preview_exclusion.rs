//! プレビューの自動読み込みを止める除外パターン（#1471）。
//!
//! Directory Opus のビューアペインの除外リスト（調査 #1338）に相当する。低速なネットワーク共有や
//! 巨大なファイルで、**選んだだけで**読み込みが走るのを止める。除外に当たったファイルも詳細
//! （種類・サイズ・更新日時）は一覧が持っている値で出し、本文は利用者が明示的に頼んだときだけ読む。
//!
//! # 1 要素ごとに「場所」か「名前」かを決める
//!
//! `[preview] excludes` の各要素は、区切り（`\` `/`）かドライブの `:` を含めば**場所**、
//! 含まなければ**名前**として読む:
//!
//! - 場所 … `\\*`（ネットワーク全体）・`L:\*`（ドライブ丸ごと）・`C:\work\big`（フォルダー配下）。
//!   照合は自動更新の除外（#1375）と同じ [`PathPatterns`] で、そのフォルダー自身と配下すべてに
//!   当たる。**同じ書き方が監視とプレビューで違う範囲を指さないように**、規則を共用している。
//! - 名前 … `*.pdf`・`*.iso`。ファイル名全体と大文字小文字を無視して照合する。
//!
//! 要素を 2 つの欄に分けないのは、DOpus の除外リストが 1 本で両方を書く形で、利用者がそれを
//! そのまま持ち込めるようにするため。
//!
//! 場所のパターンは項目の `path` の文字列表現に当てる。ローカル・UNC・割り当てドライブでは
//! 実パスそのもの、クラウドや書庫では各 FS の内部パスになる（`gdrive://*` のようにも書ける）。
//! 書庫の中は、呼び出し側（`PreviewController::holds_back`）が書庫ファイルの場所でも照合する。
//! 接続型 FS（SFTP / FTP / WebDAV / S3）の `path` はサーバー上の絶対パスで接続先を含まないので、
//! 同じ呼び出し側がアドレスバーの形の URL（`sftp://alice@nas.local:22/home/alice/a.txt`）でも
//! 照合する（#2435）。`sftp://*@nas.local:*` のようにサーバー単位で書ける。URL は常にポートを
//! 含むので、ホスト名の直後に `:` を書けば `nas.local2` のような別ホストを巻き込まない。
//!
//! # 設定を配るのではなく解決器を配る
//!
//! 起動時と設定変更時に 1 度だけ組み、選択が動くたびには正規表現をコンパイルしない
//! （`WatchTuning` と同じ形）。

use crate::domain::config::AppConfig;
use crate::domain::path_patterns::PathPatterns;
use crate::domain::wildcard::wildcard_to_regex;
use regex::{Regex, RegexBuilder};
use std::path::Path;

/// 要素が「場所」を指すか。区切りかドライブの `:` を含むものを場所として読む。
fn is_place_pattern(element: &str) -> bool {
    element.contains(['\\', '/', ':'])
}

/// プレビューの自動読み込みの除外（#1471）。[`Self::from_config`] で組む。
#[derive(Debug, Clone, Default)]
pub struct PreviewExclusion {
    /// 場所のパターン。
    places: PathPatterns,
    /// 名前のパターンの正規化済み原文（trim + 小文字化）。[`PartialEq`] はこちらで比べる。
    names: Vec<String>,
    /// `names` を全体一致・大文字小文字無視の正規表現へコンパイルしたもの。
    name_regexes: Vec<Regex>,
}

/// 等価判定は設定由来の値だけで行う（コンパイル済み正規表現は入力から決まる）。
/// 設定変更で「出し直すか」の判定に使う。
impl PartialEq for PreviewExclusion {
    fn eq(&self, other: &Self) -> bool {
        self.places == other.places && self.names == other.names
    }
}

impl Eq for PreviewExclusion {}

impl PreviewExclusion {
    /// 設定から組む。`[preview]` セクションや `excludes` が無ければ何も除外しない（現行挙動）。
    pub fn from_config(config: &AppConfig) -> Self {
        let raw = config
            .preview
            .as_ref()
            .and_then(|c| c.excludes.as_deref())
            .unwrap_or_default();
        Self::from_patterns(raw)
    }

    /// 生のパターン列から組む。空白だけの要素は捨てる。
    pub fn from_patterns<S: AsRef<str>>(raw: &[S]) -> Self {
        let mut places = Vec::new();
        let mut names = Vec::new();
        for element in raw.iter().map(|p| p.as_ref().trim()) {
            if element.is_empty() {
                continue;
            }
            if is_place_pattern(element) {
                places.push(element.to_string());
            } else {
                names.push(element.to_lowercase());
            }
        }
        let name_regexes = names
            .iter()
            .filter_map(|n| {
                RegexBuilder::new(&wildcard_to_regex(n).0)
                    .case_insensitive(true)
                    .build()
                    .ok()
            })
            .collect();
        Self {
            places: PathPatterns::new(&places),
            names,
            name_regexes,
        }
    }

    /// 何も除外しないか。
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.places.is_empty() && self.name_regexes.is_empty()
    }

    /// ファイル（`path` / `name`）の自動読み込みを止めるか。場所と名前のどちらかに当たれば止める。
    pub fn excludes_file(&self, path: &Path, name: &str) -> bool {
        self.excludes_place(path) || self.name_regexes.iter().any(|re| re.is_match(name))
    }

    /// 場所（フォルダー）に触れずにおくか。場所のパターンだけを見る。
    ///
    /// フォルダー情報のアイコン取得（描画時の `SHGetFileInfoW`）を止めるのに使う。名前の
    /// パターンは「この種類のファイルを読まない」意味なので、フォルダーには当てない。
    pub fn excludes_place(&self, path: &Path) -> bool {
        self.places.matches_at_or_under(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::PreviewConfig;

    fn exclusion(patterns: &[&str]) -> PreviewExclusion {
        PreviewExclusion::from_patterns(patterns)
    }

    /// 設定が無い・空のときは何も除外しない（現行挙動）。
    #[test]
    fn nothing_is_excluded_without_patterns() {
        let none = PreviewExclusion::from_config(&AppConfig::default());
        assert!(none.is_empty());
        assert!(!none.excludes_file(Path::new(r"\\nas\share\a.pdf"), "a.pdf"));

        let blank = exclusion(&["", "   "]);
        assert!(blank.is_empty());
    }

    /// 設定の `[preview] excludes` から組める。
    #[test]
    fn it_is_built_from_the_preview_section() {
        let config = AppConfig {
            preview: Some(PreviewConfig {
                excludes: Some(vec!["*.pdf".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let e = PreviewExclusion::from_config(&config);
        assert!(e.excludes_file(Path::new(r"C:\a\b.pdf"), "b.pdf"));
    }

    /// 名前のパターンは大文字小文字を無視してファイル名全体に当たる。場所は問わない。
    #[test]
    fn a_name_pattern_matches_the_whole_name_ignoring_case() {
        let e = exclusion(&["*.pdf"]);
        assert!(e.excludes_file(Path::new(r"C:\docs\Report.PDF"), "Report.PDF"));
        assert!(!e.excludes_file(Path::new(r"C:\docs\report.pdf.txt"), "report.pdf.txt"));
    }

    /// 名前のパターンはフォルダー（場所）には当てない。`*.pdf` という名前のフォルダーの
    /// アイコンまで止める意味は無い。
    #[test]
    fn a_name_pattern_does_not_exclude_a_place() {
        let e = exclusion(&["*.pdf"]);
        assert!(!e.excludes_place(Path::new(r"C:\docs\old.pdf")));
    }

    /// `\\*` はネットワーク上のパスすべてに当たり、ローカルには当たらない。
    #[test]
    fn a_unc_wildcard_excludes_every_network_path() {
        let e = exclusion(&[r"\\*"]);
        assert!(e.excludes_file(Path::new(r"\\nas\share\deep\a.png"), "a.png"));
        assert!(e.excludes_place(Path::new(r"\\nas\share")));
        assert!(!e.excludes_file(Path::new(r"C:\pics\a.png"), "a.png"));
    }

    /// ドライブ丸ごと（割り当てたネットワークドライブ `L:` を想定）。
    #[test]
    fn a_drive_pattern_excludes_the_whole_drive() {
        let e = exclusion(&[r"L:\*"]);
        assert!(e.excludes_file(Path::new(r"L:\video\a.mp4"), "a.mp4"));
        assert!(e.excludes_place(Path::new(r"L:\")));
        assert!(!e.excludes_file(Path::new(r"C:\video\a.mp4"), "a.mp4"));
    }

    /// フォルダーを指すパターンは配下に当たり、名前の接頭辞が同じ別フォルダーには当たらない。
    #[test]
    fn a_folder_pattern_excludes_its_subtree_only() {
        let e = exclusion(&[r"C:\big"]);
        assert!(e.excludes_file(Path::new(r"C:\big\sub\a.iso"), "a.iso"));
        assert!(!e.excludes_file(Path::new(r"C:\bigger\a.iso"), "a.iso"));
    }

    /// 場所と名前を混ぜて書ける（DOpus の除外リストと同じ 1 本の欄）。
    #[test]
    fn places_and_names_can_be_mixed() {
        let e = exclusion(&[r"\\*", "*.iso"]);
        assert!(e.excludes_file(Path::new(r"C:\a.iso"), "a.iso"));
        assert!(e.excludes_file(Path::new(r"\\nas\s\a.txt"), "a.txt"));
        assert!(!e.excludes_file(Path::new(r"C:\a.txt"), "a.txt"));
    }

    /// 接続先を含む URL 形のパターン（#2435）。接続先を指す行は祖先として配下に当たる。
    /// 大文字小文字は区別しない。別ホストには当たらない。
    ///
    /// **ホスト名の直後に `:` を書く形（仕様書が勧める形）が、名前の伸びた別ホストやパス中の
    /// 同じ文字列を巻き込まないこと。** `*` は区切りもまたぐので、`sftp://*@nas.local*` と
    /// 書くと `nas.local2` にも、別ホストの `me@nas.local.txt` にも当たる。
    #[test]
    fn a_connection_url_pattern_covers_its_host() {
        let host = exclusion(&["sftp://*@nas.local:*"]);
        assert!(host.excludes_place(Path::new("sftp://alice@nas.local:22/home/a.txt")));
        assert!(host.excludes_place(Path::new("SFTP://Alice@NAS.local:22/home")));
        assert!(!host.excludes_place(Path::new("sftp://alice@other.local:22/home/a.txt")));
        assert!(!host.excludes_place(Path::new("sftp://alice@nas.local2:22/home/a.txt")));
        assert!(!host.excludes_place(Path::new(
            "sftp://bob@other.local:22/home/bob/me@nas.local.txt"
        )));

        // ユーザー名を書かない URL（匿名の WebDAV など）は `@` を持たないので、ホストから書く。
        let anonymous = exclusion(&["ftp://nas.local:*"]);
        assert!(anonymous.excludes_place(Path::new("ftp://nas.local:21/pub/a.txt")));
        assert!(!anonymous.excludes_place(Path::new("ftp://mynas.local:21/pub/a.txt")));

        let root = exclusion(&["sftp://alice@nas.local:22"]);
        assert!(root.excludes_place(Path::new("sftp://alice@nas.local:22/home/alice/a.txt")));
        assert!(!root.excludes_place(Path::new("sftp://alice@nas.local:2222/home/a.txt")));
    }

    /// 等価判定は書いた内容で決まる（設定変更で出し直すかの判定に使う）。
    #[test]
    fn equality_follows_the_written_patterns() {
        assert_eq!(exclusion(&["*.PDF"]), exclusion(&[" *.pdf "]));
        assert_ne!(exclusion(&["*.pdf"]), exclusion(&["*.iso"]));
        assert_eq!(PreviewExclusion::default(), exclusion(&[]));
    }
}
