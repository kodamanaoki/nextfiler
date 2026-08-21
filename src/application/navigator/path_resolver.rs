use crate::domain::virtual_path::VirtualPath;
use std::path::{Component, PathBuf};

/// パス正規化ロジックを担当する。ステートレスな純粋関数として実装する。
pub struct PathResolver;

impl PathResolver {
    /// 入力パスを正規化する。
    /// - `..` / `.` を解決する（`VirtualPath::normalize()` に委譲）
    /// - ルート相対パス（`\` / `/` 始まり）は `base` のドライブレターを補完して解決する
    pub fn normalize(base: &VirtualPath, input: VirtualPath) -> VirtualPath {
        let mut path = input.normalize();

        // ルート相対パス（例: `\` → `C:\`）の解決
        if let VirtualPath::Physical(p) = &path
            && p.is_relative()
            && (p.starts_with("\\") || p.starts_with("/"))
            && let VirtualPath::Physical(current_p) = base
            && let Some(Component::Prefix(prefix)) = current_p.components().next()
        {
            let drive = prefix.as_os_str();
            let mut resolved = PathBuf::from(drive);
            resolved.push(p);
            path = VirtualPath::Physical(resolved).normalize();
        }

        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn phys(s: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(s))
    }

    // 基本的な `..` 解決
    #[test]
    fn normalize_removes_parent_dir() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\foo\bar\.."));
        assert_eq!(result, phys(r"C:\foo"));
    }

    // `..` の連続適用でルートを超えようとしてもルート（C:\）に留まる
    #[test]
    fn normalize_dotdot_cannot_exceed_root() {
        // pop() は C:\ より上に行けないため、余分な .. は無視される
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\foo\..\..\..\bar"));
        assert_eq!(result, phys(r"C:\bar"));
    }

    // バックスラッシュ始まりのルート相対パスにドライブレターを補完する
    #[test]
    fn normalize_root_relative_backslash_prepends_drive() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\foo\bar"));
        assert_eq!(result, phys(r"C:\foo\bar"));
    }

    // スラッシュ始まりのルート相対パスにもドライブレターを補完する
    #[test]
    fn normalize_root_relative_slash_prepends_drive() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"/foo/bar"));
        assert_eq!(result, phys(r"C:\foo\bar"));
    }

    // ルート相対パスに `..` が含まれる場合も正規化される
    #[test]
    fn normalize_root_relative_with_dotdot() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\foo\..\bar"));
        assert_eq!(result, phys(r"C:\bar"));
    }

    // 入力が既に別ドライブの絶対パスならドライブ補完しない
    #[test]
    fn normalize_different_drive_unchanged() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"D:\foo"));
        assert_eq!(result, phys(r"D:\foo"));
    }

    // 空文字列の入力は空のまま
    #[test]
    fn normalize_empty_input() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(""));
        assert_eq!(result, phys(""));
    }

    // ドライブルートのみ（C:\）はそのまま
    #[test]
    fn normalize_drive_root_only() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"C:\"));
        assert_eq!(result, phys(r"C:\"));
    }

    // UNCパスの `..` を正規化する（ドライブ補完は行わない）
    #[test]
    fn normalize_unc_path_resolves_dotdot() {
        let result =
            PathResolver::normalize(&phys(r"C:\current"), phys(r"\\server\share\foo\..\bar"));
        assert_eq!(result, phys(r"\\server\share\bar"));
    }

    // UNCパスの `..` がサーバー共有より上に行こうとしても留まる
    #[test]
    fn normalize_unc_dotdot_cannot_exceed_share_root() {
        let result = PathResolver::normalize(&phys(r"C:\current"), phys(r"\\server\share\..\.."));
        assert_eq!(result, phys(r"\\server\share"));
    }

    /// **クエリ付きの OneDrive / SharePoint でも、ナビゲーション境界を越えて子が残る**
    /// （#1795 / PR #1803 レビュー P2）。
    ///
    /// `current.join(child)` は `Navigator::prepare_set_path()` → [`PathResolver::normalize`]
    /// → `VirtualPath::normalize()` を必ず通る。#1795 以前はここで**子ごと消えていた**——
    /// `join()` がクエリの後ろへ子を付けていたため、`url::Url` から見ると
    /// `role=personal/a.txt` がまるごと**クエリの値**になり `path_segments()` に `a.txt` が
    /// 現れなかった（実測: `…/My%20Work?role=personal` + `a.txt` → `…/My%20Work`＝**元居た
    /// フォルダー自身**へ移動していた）。`join()` 単体のテストはこの境界を見ていないので、
    /// ここで対にして縛る。
    ///
    /// # クエリの行方が 2 通りに分かれるのは意図した非対称
    ///
    /// - **共有リンクのトークンは残る。** `normalize()` に共有リンクのガードがあり、
    ///   `?e=…` を持つ URL は素通しされる。Graph の `GET /shares/{id}` が URL 全体を base64
    ///   したものを取る以上、ここで落とすとリンクを解決できなくなる。
    /// - **非トークンのクエリ（`?role=` / `?x=`）は落ちる。** `normalize()` は「同じ場所か」の
    ///   判定キー（#1712）で、`…/My Work?role=personal` と `…/My Work` は**同じ場所**。残すと
    ///   同じフォルダーが 2 枚のタブに分かれ、履歴の重複排除も外れる。#1788（Dropbox）が
    ///   「クエリは場所ではない」と結論したのと同じ判断。
    ///
    /// つまり #1795 の不変条件——クエリは**最終セグメントの一部ではない**——は `file_name()` /
    /// `join()` の話であって、`normalize()` がロケーション同一性のために非トークンのクエリを
    /// 捨てることとは両立する。
    #[test]
    fn navigation_keeps_the_child_of_a_query_bearing_cloud_url() {
        for (base_url, navigated_url) in [
            // 非トークンのクエリ: 子は残り、クエリは同一性のために落ちる。
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
                "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work/a.txt",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/u/Documents?x=1",
                "https://contoso-my.sharepoint.com/personal/u/Documents/a.txt",
            ),
            (
                "https://contoso.sharepoint.com/sites/Team?x=1",
                "https://contoso.sharepoint.com/sites/Team/a.txt",
            ),
            // 共有リンク: 子もトークンも残る。
            (
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
                "https://contoso.sharepoint.com/:f:/s/Team/Ec12345/a.txt?e=abcd",
            ),
            (
                "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999?e=zz",
                "https://contoso-my.sharepoint.com/:f:/g/personal/u/Ec999/a.txt?e=zz",
            ),
            (
                "https://1drv.ms/f/s!abcd?e=xyz",
                "https://1drv.ms/f/s!abcd/a.txt?e=xyz",
            ),
        ] {
            let base = VirtualPath::from_string(base_url);
            let navigated = PathResolver::normalize(&base, base.join("a.txt"));
            assert_eq!(
                navigated.to_canonical_url(),
                navigated_url,
                "ナビゲーション後の URL: {base_url}"
            );
            // 子そのものが残っていること。URL 比較だけだと、末尾が別の綴りへ化けても
            // 期待値を書き換えれば通ってしまう。
            assert_eq!(
                navigated.file_name().as_deref(),
                Some("a.txt"),
                "子の名前: {base_url}"
            );
        }
    }

    /// 上のテストの非対称を**同一性の側から**縛る（#1712 / #1795）。
    ///
    /// `normalize()` が非トークンのクエリを落とすのは意図であって取りこぼしではない。ここを
    /// 「クエリも保持する」へ変えると、この 2 つの `assert` が同時に壊れる。
    #[test]
    fn normalize_treats_a_non_token_query_as_the_same_location_but_a_sharing_token_as_a_different_one()
     {
        let with_query = VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal",
        );
        let bare = VirtualPath::from_string(
            "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work",
        );
        assert_eq!(
            with_query.normalize(),
            bare.normalize(),
            "`?role=` は表示切り替えであって場所ではない＝タブは合流する（#1712）"
        );

        // 共有リンクはトークンが場所の一部。落とすと別のリンクと区別が付かなくなる。
        let link =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd");
        let link_without_token =
            VirtualPath::from_string("https://contoso.sharepoint.com/:f:/s/Team/Ec12345");
        assert_ne!(
            link.normalize(),
            link_without_token.normalize(),
            "共有リンクのトークンは同一性の一部"
        );
    }
}
