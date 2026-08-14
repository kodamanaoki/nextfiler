//! 更新チェック（#803）の純粋ロジック — リリースタグのバージョン比較と取得元の抽象。
//!
//! GitHub Releases の最新リリースを取り出す実装（HTTP）は infrastructure 側にあり、
//! ここは「タグ文字列をどう解釈し、どちらが新しいか」だけを持つ。判断を domain に
//! 置くことで、通信なしでバージョン比較の境界をテストできる。
//!
//! スコープは通知のみ。ダウンロードや自己置換（self-update）は行わない。

use crate::domain::error::AppError;

/// `major.minor.patch` の 3 数値だけを持つリリースバージョン。
///
/// 導出した `Ord` は宣言順（major → minor → patch）の辞書順比較になるため、
/// そのまま新旧の判定に使える。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl ReleaseVersion {
    /// リリースタグ（`v1.2.3` / `1.2.3` / `v1.2`）を解釈する。解釈できなければ `None`。
    ///
    /// - 先頭の `v` / `V` は 1 文字だけ取り除く（GitHub のリリースタグは `v*`）。
    /// - **プレリリース・ビルドメタ（`-` / `+` を含むタグ）は `None`**。安定版だけを
    ///   通知対象にしたいので、判定できないものは「新版なし」に倒す。
    ///   `/releases/latest` はそもそも prerelease を返さないが、タグ命名は自由なので
    ///   ここでも弾いておく。
    /// - **要素はちょうど 3 つを要求する**。`v1` / `v1.2` のような短縮タグも、4 要素以上の
    ///   タグも `None`。リリース手順が `vMAJOR.MINOR.PATCH` を契約にしているため、
    ///   そこから外れたタグは「タグ付けミス」の可能性が高い。欠けた要素を 0 で補うと、
    ///   ミスのたびに利用者を誤ったリリースへ誘導してしまう。
    /// - 数値でない要素・空文字は `None`。
    pub fn parse(tag: &str) -> Option<Self> {
        let tag = tag.trim();
        let tag = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
        if tag.contains('-') || tag.contains('+') {
            return None;
        }

        let mut components = tag.split('.');
        let major = components.next()?.parse::<u64>().ok()?;
        let minor = components.next()?.parse::<u64>().ok()?;
        let patch = components.next()?.parse::<u64>().ok()?;
        if components.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

/// 取得できた最新リリースの情報。`html_url` はブラウザーで開くリリースページ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// リリースタグ（`v1.2.3`）。通知の表示にも使う。
    pub tag: String,
    /// リリースページの URL。トーストのクリックで開く。
    pub html_url: String,
}

/// 最新リリースの取得元。実装は infrastructure の `GitHubReleaseSource`。
///
/// 呼び出しは HTTP を伴うため **UI スレッドから直接呼ばないこと**（背景スレッドで
/// 実行して結果を `AppMessage` で UI へ渡す）。
pub trait ReleaseSource: Send + Sync {
    fn latest_release(&self) -> Result<ReleaseInfo, AppError>;
}

/// `current` より `latest` が新しいときだけ `true`。
///
/// どちらかのタグを解釈できない場合は `false`（＝通知しない）。判定できないものを
/// 「新版あり」に倒すと、毎起動で無意味な通知が出続けてしまう。
pub fn is_newer(latest_tag: &str, current_version: &str) -> bool {
    match (
        ReleaseVersion::parse(latest_tag),
        ReleaseVersion::parse(current_version),
    ) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ver(major: u64, minor: u64, patch: u64) -> ReleaseVersion {
        ReleaseVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn parses_tags_with_and_without_v_prefix() {
        assert_eq!(ReleaseVersion::parse("v1.2.3"), Some(ver(1, 2, 3)));
        assert_eq!(ReleaseVersion::parse("1.2.3"), Some(ver(1, 2, 3)));
        assert_eq!(ReleaseVersion::parse("V1.2.3"), Some(ver(1, 2, 3)));
        // 前後の空白は許容する（タグ名の手入力ぶれ）。
        assert_eq!(ReleaseVersion::parse("  v1.2.3 "), Some(ver(1, 2, 3)));
    }

    /// 短縮タグ（`v1` / `v1.2`）は受理しない。0 で補うと、タグ付けミスのたびに
    /// 誤ったリリースへ誘導してしまう。
    #[test]
    fn rejects_shortened_tags() {
        assert_eq!(ReleaseVersion::parse("v1.2"), None);
        assert_eq!(ReleaseVersion::parse("v2"), None);
        // 短縮タグを新版として扱わない（v0.1.0 の利用者に v1 を通知しない）。
        assert!(!is_newer("v1", "0.1.0"));
        assert!(!is_newer("v1.2", "0.1.0"));
    }

    /// プレリリース・ビルドメタは通知対象外（安定版だけを知らせる）。
    #[test]
    fn rejects_prerelease_and_build_metadata() {
        assert_eq!(ReleaseVersion::parse("v1.2.3-beta.1"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.3+20260729"), None);
    }

    #[test]
    fn rejects_unparsable_tags() {
        assert_eq!(ReleaseVersion::parse(""), None);
        assert_eq!(ReleaseVersion::parse("v"), None);
        assert_eq!(ReleaseVersion::parse("release"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.3.4"), None);
        assert_eq!(ReleaseVersion::parse("v1..3"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.x"), None);
    }

    #[test]
    fn detects_newer_release_on_each_component() {
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("v0.1.2", "0.1.1"));
    }

    /// 同版・旧版では通知しない（毎起動の通知を避ける最重要ケース）。
    #[test]
    fn does_not_report_same_or_older_release() {
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        assert!(!is_newer("v1.0.0", "1.0.1"));
    }

    /// 解釈できないタグは「新版なし」に倒す。
    #[test]
    fn treats_unparsable_versions_as_not_newer() {
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("v9.9.9", "not-a-version"));
        assert!(!is_newer("v9.9.9-rc.1", "0.1.0"));
    }
}
