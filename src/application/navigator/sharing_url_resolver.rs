use crate::domain::FileSystem;
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

/// 共有リンク URL（/:f:/s/、/:f:/g/、1drv.ms 等）を正規 URL に解決する。
pub struct SharingUrlResolver;

impl SharingUrlResolver {
    /// 共有リンクであれば `fs` 経由で正規 URL に解決して返す。
    /// 共有リンクでなければ `path` をそのまま返す。
    pub fn resolve(path: VirtualPath, fs: &Arc<dyn FileSystem>) -> VirtualPath {
        let url = match &path {
            VirtualPath::SharePoint { url } | VirtualPath::OneDrive { url }
                if VirtualPath::is_sharepoint_sharing_url(url) =>
            {
                url.clone()
            }
            _ => return path,
        };
        fs.resolve_canonical_path(&PathBuf::from(&url))
            .map(|p| VirtualPath::from_string(&p.to_string_lossy()))
            .unwrap_or(path)
    }
}
