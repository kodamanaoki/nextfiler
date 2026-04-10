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
