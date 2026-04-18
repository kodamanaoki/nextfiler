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
        let result = PathResolver::normalize(
            &phys(r"C:\current"),
            phys(r"\\server\share\foo\..\bar"),
        );
        assert_eq!(result, phys(r"\\server\share\bar"));
    }

    // UNCパスの `..` がサーバー共有より上に行こうとしても留まる
    #[test]
    fn normalize_unc_dotdot_cannot_exceed_share_root() {
        let result = PathResolver::normalize(
            &phys(r"C:\current"),
            phys(r"\\server\share\..\.."),
        );
        assert_eq!(result, phys(r"\\server\share"));
    }
}
