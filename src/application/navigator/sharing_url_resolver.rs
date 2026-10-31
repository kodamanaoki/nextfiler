use crate::domain::FileSystem;
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

/// Resolves a sharing-link URL (`/:f:/s/`, `/:f:/g/`, `1drv.ms`, Dropbox's `/scl/fo/`, etc.) to
/// its canonical URL.
pub struct SharingUrlResolver;

impl SharingUrlResolver {
    /// If it is a sharing link, resolves it to the canonical URL through `fs` and returns that.
    /// If it is not a sharing link, returns `path` as it is.
    pub fn resolve(path: VirtualPath, fs: &Arc<dyn FileSystem>) -> VirtualPath {
        // Which spellings are sharing links is decided at a single merge point, the domain (#1796 /
        // #1806). If a per-service predicate were copied here, only this substitution would be left
        // behind when support is added.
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
