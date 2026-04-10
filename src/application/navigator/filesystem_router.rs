use crate::application::auth_service::AuthService;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

/// パスの種別に応じて適切な `FileSystem` 実装を選択する。
/// FileSystem の追加・削除はこのファイルだけで完結する。
pub struct FileSystemRouter {
    local_fs: Arc<dyn FileSystem>,
    shell_fs: Arc<dyn FileSystem>,
    sharepoint_fs: Option<Arc<dyn FileSystem>>,
    onedrive_business_fs: Option<Arc<dyn FileSystem>>,
    onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
    auth_service: Option<Arc<AuthService>>,
    onedrive_business_auth_service: Option<Arc<AuthService>>,
    onedrive_personal_auth_service: Option<Arc<AuthService>>,
    providers: Vec<Arc<dyn ArchiveProvider>>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
}

impl FileSystemRouter {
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
    ) -> Self {
        Self {
            local_fs,
            shell_fs,
            sharepoint_fs,
            onedrive_business_fs: None,
            onedrive_personal_fs: None,
            auth_service,
            onedrive_business_auth_service,
            onedrive_personal_auth_service,
            providers,
            archive_fs_factory,
        }
    }

    pub fn local_fs(&self) -> Arc<dyn FileSystem> {
        self.local_fs.clone()
    }

    /// パスに対応する `FileSystem` 実装を返す。
    /// アーカイブ FS の再利用判定のために `current_fs` と `current_path` を受け取る。
    pub fn resolve(
        &mut self,
        path: &VirtualPath,
        current_fs: &Arc<dyn FileSystem>,
        current_path: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Physical(_) => Ok(self.local_fs.clone()),

            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // 同じアーカイブ内を移動している場合は FS を再生成しない
                let need_create_fs = !matches!(
                    current_path,
                    VirtualPath::Archive { archive_path: cur, .. } if cur == archive_path
                );

                let fs = if need_create_fs {
                    let provider = self
                        .providers
                        .iter()
                        .find(|p| p.supports(archive_path))
                        .ok_or_else(|| {
                            AppError::ArchiveError(format!(
                                "No provider found for archive: {}",
                                archive_path.display()
                            ))
                        })?;
                    self.archive_fs_factory
                        .create(archive_path.clone(), provider.clone())
                } else {
                    current_fs.clone()
                };

                if !fs.exists(internal_path) {
                    return Err(AppError::PathNotFound(format!(
                        "Path does not exist in archive: {}",
                        internal_path.display()
                    )));
                }
                Ok(fs)
            }

            VirtualPath::Shell(s) => {
                let p = PathBuf::from(s);
                if !self.shell_fs.exists(&p) {
                    return Err(AppError::PathNotFound(format!(
                        "Shell path does not exist: {}",
                        s
                    )));
                }
                Ok(self.shell_fs.clone())
            }

            VirtualPath::SharePoint { .. } => {
                if self.sharepoint_fs.is_none()
                    && let Some(auth) = self.auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let sp_fs =
                        crate::infrastructure::sharepoint_filesystem::SharePointFileSystem::new(
                            auth.clone(),
                        );
                    self.sharepoint_fs = Some(Arc::new(sp_fs));
                }

                let sp_fs = self.sharepoint_fs.as_ref().ok_or_else(|| {
                    AppError::SharePointError(
                        "SharePoint is not configured or not logged in".to_string(),
                    )
                })?;
                Ok(sp_fs.clone())
            }

            VirtualPath::OneDrive { url } => {
                // URL でビジネス / 個人を判別する
                // 個人: onedrive.live.com, 1drv.ms（個人用短縮共有リンク）
                // ビジネス: {tenant}-my.sharepoint.com
                let is_personal = url.contains("onedrive.live.com") || url.contains("1drv.ms");

                if is_personal {
                    if self.onedrive_personal_fs.is_none()
                        && let Some(auth) = self.onedrive_personal_auth_service.as_ref()
                        && auth.is_authenticated()?
                    {
                        let odp_fs =
                            crate::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                                auth.clone(),
                                crate::infrastructure::onedrive_filesystem::OneDriveType::Personal,
                            );
                        self.onedrive_personal_fs = Some(Arc::new(odp_fs));
                    }
                    let odp_fs = self.onedrive_personal_fs.as_ref().ok_or_else(|| {
                        AppError::OneDriveError(
                            "OneDrive Personal is not configured or not logged in".to_string(),
                        )
                    })?;
                    Ok(odp_fs.clone())
                } else {
                    if self.onedrive_business_fs.is_none()
                        && let Some(auth) = self.onedrive_business_auth_service.as_ref()
                        && auth.is_authenticated()?
                    {
                        let odb_fs =
                            crate::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                                auth.clone(),
                                crate::infrastructure::onedrive_filesystem::OneDriveType::Business,
                            );
                        self.onedrive_business_fs = Some(Arc::new(odb_fs));
                    }
                    let odb_fs = self.onedrive_business_fs.as_ref().ok_or_else(|| {
                        AppError::OneDriveError(
                            "OneDrive for Business is not configured or not logged in".to_string(),
                        )
                    })?;
                    Ok(odb_fs.clone())
                }
            }
        }
    }

    // ─── テスト用インジェクション ────────────────────────────────────────────
    #[cfg(test)]
    pub fn inject_onedrive_personal_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.onedrive_personal_fs = Some(fs);
    }

    #[cfg(test)]
    pub fn inject_onedrive_business_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.onedrive_business_fs = Some(fs);
    }
}
