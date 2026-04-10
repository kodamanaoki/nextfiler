mod filesystem_router;
mod navigation_history;
mod path_resolver;

pub use filesystem_router::FileSystemRouter;
pub use navigation_history::NavigationHistory;
pub use path_resolver::PathResolver;

use crate::application::auth_service::AuthService;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::{FileItem, FileSystem};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Navigator {
    router: FileSystemRouter,
    history: NavigationHistory,
    current_fs: Arc<dyn FileSystem>,
    current_path: VirtualPath,
}

impl Navigator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        sharepoint_fs: Option<Arc<dyn FileSystem>>,
        auth_service: Option<Arc<AuthService>>,
        onedrive_business_auth_service: Option<Arc<AuthService>>,
        onedrive_personal_auth_service: Option<Arc<AuthService>>,
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
        start_path: PathBuf,
    ) -> Self {
        let initial_path = VirtualPath::from_physical(start_path);
        let router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs,
            sharepoint_fs,
            auth_service,
            onedrive_business_auth_service,
            onedrive_personal_auth_service,
            archive_fs_factory,
            providers,
        );
        Self {
            router,
            history: NavigationHistory::new(initial_path.clone()),
            current_fs: local_fs,
            current_path: initial_path,
        }
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        &self.current_path
    }

    pub fn get_history(&self) -> (&[VirtualPath], usize) {
        self.history.as_slice_with_index()
    }

    pub fn get_current_fs(&self) -> Arc<dyn FileSystem> {
        self.current_fs.clone()
    }

    pub fn restore_history(&mut self, history: Vec<VirtualPath>, index: usize) {
        if self.history.restore(history, index) {
            self.current_path = self.history.current().clone();
            let _ = self.apply_path(self.current_path.clone());
        }
    }

    pub fn set_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        let path = PathResolver::normalize(&self.current_path, path);

        // 新しいパスに対応する FS を解決
        let next_fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;

        // そのパスでリスト取得ができるか試みる
        let items = match &path {
            VirtualPath::Physical(p) => next_fs.list_directory(p),
            VirtualPath::Archive { internal_path, .. } => next_fs.list_directory(internal_path),
            VirtualPath::Shell(s) => next_fs.list_directory(&PathBuf::from(s)),
            VirtualPath::SharePoint { url } => next_fs.list_directory(&PathBuf::from(url)),
            VirtualPath::OneDrive { url } => next_fs.list_directory(&PathBuf::from(url)),
        }?;

        // 成功した場合のみ状態を更新
        self.current_fs = next_fs;

        // Physical パスをファイルシステム上の実際の表記（大文字小文字含む）に正規化する。
        // 例: ユーザーが "c:\home" と入力しても "C:\home" として格納される。
        let mut path = path;
        if let VirtualPath::Physical(p) = &path {
            let normalized = self.current_fs.canonicalize_path(p);
            path = VirtualPath::Physical(normalized);
        }

        // 共有リンク（/:f:/s/ 等）でナビゲートした場合、解決済みの正規 URL に差し替える。
        // 共有リンクのまま current_path に格納すると parent() が誤解析してしまうため。
        if let VirtualPath::SharePoint { url } = &path
            && VirtualPath::is_sharepoint_sharing_url(url)
            && let Some(resolved) = self.current_fs.resolve_canonical_path(&PathBuf::from(url))
        {
            path = VirtualPath::from_string(&resolved.to_string_lossy());
        }
        // OneDrive sharing URL（/:f:/g/ 等）も同様に正規 URL へ差し替える。
        if let VirtualPath::OneDrive { url } = &path
            && VirtualPath::is_sharepoint_sharing_url(url)
            && let Some(resolved) = self.current_fs.resolve_canonical_path(&PathBuf::from(url))
        {
            path = VirtualPath::from_string(&resolved.to_string_lossy());
        }

        self.history.push(path.clone());
        self.current_path = path;

        Ok(items)
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, AppError> {
        match &self.current_path {
            VirtualPath::Physical(p) => self.current_fs.list_directory(p),
            VirtualPath::Archive { internal_path, .. } => {
                self.current_fs.list_directory(internal_path)
            }
            VirtualPath::Shell(s) => {
                let p = PathBuf::from(s);
                self.current_fs.list_directory(&p)
            }
            VirtualPath::SharePoint { url } => self.current_fs.list_directory(&PathBuf::from(url)),
            VirtualPath::OneDrive { url } => self.current_fs.list_directory(&PathBuf::from(url)),
        }
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(parent) = self.current_path.parent() {
            self.set_path(parent)
        } else {
            Ok(self.list_current()?)
        }
    }

    pub fn get_display_name(&self) -> String {
        let path = match &self.current_path {
            VirtualPath::Physical(p) => p,
            VirtualPath::Archive { internal_path, .. } => internal_path,
            VirtualPath::Shell(s) => &PathBuf::from(s),
            VirtualPath::SharePoint { url } => &PathBuf::from(url.as_str()),
            VirtualPath::OneDrive { url } => &PathBuf::from(url.as_str()),
        };
        let name = self
            .current_fs
            .get_display_name(path)
            .unwrap_or_else(|| self.current_path.to_string_lossy());
        // SharePoint/OneDrive のパス名はパーセントエンコードされているためデコードする
        match &self.current_path {
            VirtualPath::SharePoint { .. } | VirtualPath::OneDrive { .. } => {
                urlencoding::decode(&name)
                    .map(|s| s.into_owned())
                    .unwrap_or(name)
            }
            _ => name,
        }
    }

    pub fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.router.local_fs().list_drives()
    }

    pub fn go_back(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.back() {
            let path: VirtualPath = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn go_forward(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.forward() {
            let path: VirtualPath = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_forward()
    }

    fn apply_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        self.current_fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;
        self.current_path = path;
        self.list_current()
    }

    /// パスに対応する `FileSystem` 実装を返す。
    /// ファイル操作（コピー・移動）の宛先 FS 解決などに presentation 層から使用される。
    pub fn resolve_fs(&mut self, path: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.router
            .resolve(path, &self.current_fs, &self.current_path)
    }
}

#[cfg(test)]
impl Navigator {
    fn inject_onedrive_personal_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_personal_fs(fs);
    }

    fn inject_onedrive_business_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_business_fs(fs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::tests::mocks::{MockArchiveProvider, MockFactory, MockFileSystem};

    #[test]
    fn test_navigator_new() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        );

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    #[test]
    fn test_navigator_set_path_success() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test"),
        );

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from(
            "C:\\test\\subdir",
        )));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test\\subdir"))
        );
    }

    #[test]
    fn test_navigator_set_path_nonexistent() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test"),
        );

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\nonexistent")));
        assert!(result.is_err());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\subdir", "C:\\test"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test\\subdir"),
        );

        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_list_drives() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        );

        let drives = nav.list_drives().expect("Failed to list drives");
        assert_eq!(drives, vec!["C:\\"]);
    }

    #[test]
    fn test_navigator_list_current() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test"),
        );

        let items = nav.list_current().expect("Failed to list current");
        // MockFileSystem returns 1 dummy file "dummy.txt"
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "dummy.txt");
    }

    #[test]
    fn test_navigator_history_navigation() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\a", "C:\\b", "C:\\c", "C:\\d",
        ]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\c")))
            .unwrap();

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\c")
        );
        assert!(nav.can_go_back());
        assert!(!nav.can_go_forward());

        // Go back to B
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        assert!(nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go back to A
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go forward to B
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );

        // New path from B should truncate forward history (C)
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\d")))
            .unwrap();
        assert!(!nav.can_go_forward());

        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        // C should be gone, next forward should be D
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\d")
        );
    }

    // --- 追加のエッジケーステスト ---

    #[test]
    fn test_enter_archive_transitions() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\data.zip"]));
        let provider = Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>;
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![provider],
            PathBuf::from("C:\\test"),
        );

        // 1. アーカイブ内に移動 (ルート)
        let archive_path = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\test\\data.zip"),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path.clone());
        assert!(result.is_ok());
        assert_eq!(nav.get_current_path(), &archive_path);

        // 2. アーカイブから物理親ディレクトリに戻る (go_up)
        // C:\test\data.zip (Archive Root) -> C:\test (Physical)
        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_history_navigation_edge_cases() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        // 初期状態で戻る/進む
        assert!(!nav.can_go_back());
        assert!(!nav.can_go_forward());

        let result = nav.go_back();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );

        let result = nav.go_forward();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn test_set_path_nonexistent_archive_internal() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));

        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
            PathBuf::from("C:\\test"),
        );

        let archive_path = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\test\\data.zip"),
            internal_path: PathBuf::from("nonexistent_folder"),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        // パスが変更されていないことを確認
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_enter_archive_no_provider() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.unknown"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
            PathBuf::from("C:\\test"),
        );

        let archive_path = VirtualPath::Archive {
            archive_path: PathBuf::from("C:\\test\\data.unknown"),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No provider found")
        );
    }

    #[test]
    fn test_navigator_normalization() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test"),
        );

        // Use a path with ".."
        let p = VirtualPath::Physical(PathBuf::from("C:\\test\\subdir\\.."));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // The current path should be normalized to "C:\test"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_root_relative_resolution() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\test"),
        );

        // Navigate using root-relative path "\"
        let p = VirtualPath::Physical(PathBuf::from("\\"));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // Should be resolved to "C:\"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    #[test]
    fn test_navigator_restore_history() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        let history = vec![
            VirtualPath::from_physical(PathBuf::from("C:\\a")),
            VirtualPath::from_physical(PathBuf::from("C:\\b")),
        ];
        nav.restore_history(history, 1);

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\b"))
        );
        let (hist, idx) = nav.get_history();
        assert_eq!(hist.len(), 2);
        assert_eq!(idx, 1);
        assert!(nav.can_go_back());
    }

    #[test]
    fn test_sharepoint_not_authenticated() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        );

        let result = nav.set_path(VirtualPath::SharePoint {
            url: "example|Documents|subfolder".to_string(),
        });
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::SharePointError(_)));
    }

    #[test]
    fn test_shell_path_not_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        );

        let result = nav.set_path(VirtualPath::Shell("::{unknown-guid}".to_string()));
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::PathNotFound(_)));
    }

    #[test]
    fn test_shell_path_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_guid = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let shell_fs = Arc::new(MockFileSystem::new(vec![shell_guid]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        );

        let result = nav.set_path(VirtualPath::Shell(shell_guid.to_string()));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Shell(shell_guid.to_string())
        );
    }

    #[test]
    fn test_go_back_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        fs.set_error(PathBuf::from("C:\\a"), "simulated list error".to_string());

        let result = nav.go_back();
        assert!(result.is_err());
    }

    #[test]
    fn test_go_forward_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.go_back().unwrap();

        fs.set_error(PathBuf::from("C:\\b"), "simulated list error".to_string());

        let result = nav.go_forward();
        assert!(result.is_err());
    }

    #[test]
    fn test_restore_history_out_of_bounds_index() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        nav.restore_history(vec![VirtualPath::from_physical(PathBuf::from("C:\\b"))], 5);

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    #[test]
    fn test_restore_history_empty_history() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\a"),
        );

        let initial_path = nav.get_current_path().clone();

        nav.restore_history(vec![], 0);

        assert_eq!(nav.get_current_path(), &initial_path);
    }

    // ─── OneDrive ナビゲーションテスト（Issue #71）──────────────────────────

    fn make_onedrive_nav() -> Navigator {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        Navigator::new(
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
            PathBuf::from("C:\\"),
        )
    }

    #[test]
    fn test_resolve_fs_onedrive_personal() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let listing_path = PathBuf::from(personal_url);
        use crate::domain::file_system::{FileItem, FileType};
        personal_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "doc.txt".to_string(),
                PathBuf::from(format!("{}/doc.txt", personal_url)),
                FileType::File,
                100,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(personal_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "Consumer OneDrive への遷移が成功するべき: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path が OneDrive であるべき"
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_personal_1drv_ms() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let sharing_url = "https://1drv.ms/f/c/351b05e83ae50a44/IgBECuU66AUbIIA1mgAAAAAAAe9dUUUP2AT_UFnPFiUliZY?e=kOJj2V";

        personal_fs.set_directory_listing(PathBuf::from(sharing_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(sharing_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "1drv.ms 共有リンクは personal FS へルーティングされるべき: {:?}",
            result
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_business() {
        let business_fs = Arc::new(MockFileSystem::new(vec![]));
        let business_url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents";

        let listing_path = PathBuf::from(business_url);
        use crate::domain::file_system::{FileItem, FileType};
        business_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "report.xlsx".to_string(),
                PathBuf::from(format!("{}/report.xlsx", business_url)),
                FileType::File,
                200,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_business_fs(business_fs.clone());

        let path = VirtualPath::from_string(business_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "Business OneDrive への遷移が成功するべき: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path が OneDrive であるべき"
        );
    }

    #[test]
    fn test_set_path_onedrive_switches_fs() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        personal_fs.set_directory_listing(PathBuf::from(personal_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let current_fs = nav.get_current_fs();
        assert_eq!(
            current_fs.fs_type_id(),
            personal_fs.fs_type_id(),
            "set_path 後は OneDrive FS が current_fs になるべき"
        );
    }

    #[test]
    fn test_list_directory_onedrive() {
        use crate::domain::file_system::{FileItem, FileType};

        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let expected_items = vec![
            FileItem::new(
                "photo.jpg".to_string(),
                PathBuf::from(format!("{}/photo.jpg", personal_url)),
                FileType::File,
                500,
                None,
                0,
            ),
            FileItem::new(
                "backup".to_string(),
                PathBuf::from(format!("{}/backup", personal_url)),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        personal_fs.set_directory_listing(PathBuf::from(personal_url), expected_items.clone());

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs);

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let items = nav.list_current().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "photo.jpg");
        assert_eq!(items[1].name, "backup");
    }
}
