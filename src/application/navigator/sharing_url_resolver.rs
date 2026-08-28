use crate::domain::FileSystem;
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

/// 共有リンク URL（`/:f:/s/`・`/:f:/g/`・`1drv.ms`・Dropbox の `/scl/fo/` 等）を
/// 正規 URL に解決する。
pub struct SharingUrlResolver;

impl SharingUrlResolver {
    /// 共有リンクであれば `fs` 経由で正規 URL に解決して返す。
    /// 共有リンクでなければ `path` をそのまま返す。
    pub fn resolve(path: VirtualPath, fs: &Arc<dyn FileSystem>) -> VirtualPath {
        // どの綴りが共有リンクかはドメインの合流点 1 本（#1796 / #1806）。サービスごとの
        // 述語をここへ書き写すと、対応を足したときにこの差し替えだけが取り残される。
        if !path.is_opaque_sharing_location() {
            return path;
        }
        let url = match &path {
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => url.clone(),
            _ => return path,
        };
        fs.resolve_canonical_path(&PathBuf::from(&url))
            .map(|p| VirtualPath::from_string(&p.to_string_lossy()))
            .unwrap_or(path)
    }
}
