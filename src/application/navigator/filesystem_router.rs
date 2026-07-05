use super::CloudFileSystems;
use crate::application::auth_service::AuthService;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// パスの種別に応じて適切な `FileSystem` 実装を選択する。
/// FileSystem の追加・削除はこのファイルだけで完結する。
pub struct FileSystemRouter {
    local_fs: Arc<dyn FileSystem>,
    shell_fs: Arc<dyn FileSystem>,
    /// すべてのルーターで共有するクラウド FS インスタンスの保管庫。
    /// 同一アカウントが全ペイン/タブで同一 `Arc` に解決されることを保証する。
    cloud_fs: Arc<CloudFileSystems>,
    auth_service: Option<Arc<AuthService>>,
    onedrive_business_auth_service: Option<Arc<AuthService>>,
    onedrive_personal_auth_service: Option<Arc<AuthService>>,
    google_drive_auth_service: Option<Arc<AuthService>>,
    dropbox_auth_service: Option<Arc<AuthService>>,
    box_auth_service: Option<Arc<AuthService>>,
    providers: Vec<Arc<dyn ArchiveProvider>>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
}

impl FileSystemRouter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_service: Option<Arc<AuthService>>,
        onedrive_business_auth_service: Option<Arc<AuthService>>,
        onedrive_personal_auth_service: Option<Arc<AuthService>>,
        google_drive_auth_service: Option<Arc<AuthService>>,
        dropbox_auth_service: Option<Arc<AuthService>>,
        box_auth_service: Option<Arc<AuthService>>,
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        Self {
            local_fs,
            shell_fs,
            cloud_fs,
            auth_service,
            onedrive_business_auth_service,
            onedrive_personal_auth_service,
            google_drive_auth_service,
            dropbox_auth_service,
            box_auth_service,
            providers,
            archive_fs_factory,
        }
    }

    pub fn local_fs(&self) -> Arc<dyn FileSystem> {
        self.local_fs.clone()
    }

    /// アーカイブファイル（物理またはネスト）を開いて中身を扱う `FileSystem` を生成する。
    /// `archive_file` が `Archive`（ネスト＝アーカイブ内アーカイブ）の場合は親アーカイブを
    /// 再帰的に開き、内側アーカイブを一時ファイルへ展開してから provider に渡す。
    fn open_archive_fs(
        &mut self,
        archive_file: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match archive_file {
            VirtualPath::Physical(p) => {
                let provider = self.find_archive_provider(p)?;
                Ok(self
                    .archive_fs_factory
                    .create(p.clone(), provider, Vec::new()))
            }
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                // 親アーカイブの中身 FS を再帰的に取得し、内側アーカイブのバイトを読み出す。
                let parent_fs = self.open_archive_fs(archive_path)?;
                let mut reader = parent_fs.open_read(internal_path)?;
                // Seek を要する provider のため、内側アーカイブを実体ファイルへ展開する。
                // 拡張子で decoder を選ぶ tar/gz 系のため、元のファイル名を保持して
                // 一時ディレクトリ内へ書き出す。
                let file_name = internal_path.file_name().ok_or_else(|| {
                    AppError::ArchiveError(format!(
                        "内側アーカイブ名を取得できません: {}",
                        internal_path.display()
                    ))
                })?;
                let (temp_dir, file_path) = spill_to_temp(&mut reader, file_name)?;
                // provider 選択は内側アーカイブのファイル名（拡張子）で判定する。
                let provider = self.find_archive_provider(&file_path)?;
                Ok(self
                    .archive_fs_factory
                    .create(file_path, provider, vec![temp_dir]))
            }
            other => Err(AppError::ArchiveError(format!(
                "Not an archive path: {}",
                other.to_string_lossy()
            ))),
        }
    }

    /// 拡張子に対応する `ArchiveProvider` を選択する。
    fn find_archive_provider(&self, path: &Path) -> Result<Arc<dyn ArchiveProvider>, AppError> {
        self.providers
            .iter()
            .find(|p| p.supports(path))
            .cloned()
            .ok_or_else(|| {
                AppError::ArchiveError(format!("No provider found for archive: {}", path.display()))
            })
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
            VirtualPath::Physical(p)
                if p.to_string_lossy()
                    == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH =>
            {
                // OneDrive トップノード（`onedrive-root://`）は Personal / Business を束ねる
                // 合成ビュー。読み取り専用の疑似 FS で配下のドライブルートを列挙する（#608）。
                // 認証状態に依存せず常にプレースホルダーを含めて列挙するため、毎回構築する。
                Ok(Arc::new(
                    crate::infrastructure::onedrive_root_filesystem::OneDriveRootFileSystem::new(
                        self.onedrive_personal_auth_service.clone(),
                        self.onedrive_business_auth_service.clone(),
                    ),
                ))
            }

            VirtualPath::Physical(p)
                if {
                    let s = p.to_string_lossy();
                    s == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH
                        || s.starts_with(
                            crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX,
                        )
                } =>
            {
                // SharePoint トップノード（`sharepoint-root://`）／サイトノード
                // （`sharepoint-site://{url}`）は登録サイト/ライブラリを束ねる合成ビュー。
                // 読み取り専用の疑似 FS で配下を列挙する（#609）。登録フォルダーは随時
                // 変わり得るため毎回構築する。
                Ok(Arc::new(
                    crate::infrastructure::sharepoint_root_filesystem::SharePointRootFileSystem::new(
                        self.cloud_fs.registered_folder_manager(),
                    ),
                ))
            }

            VirtualPath::Physical(p)
                if p.to_string_lossy()
                    == crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH =>
            {
                // 「ドライブ」セクション見出し（`drives://`）はローカルドライブ一覧を
                // 束ねる合成ビュー（#656）。ドライブ構成は随時変わり得るため毎回構築する。
                Ok(Arc::new(
                    crate::infrastructure::drives_root_filesystem::DrivesRootFileSystem::new(
                        self.local_fs.clone(),
                    ),
                ))
            }

            VirtualPath::Physical(p)
                if p.to_string_lossy()
                    == crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH =>
            {
                // 「クラウドドライブ」セクション見出し（`cloud://`）は有効クラウドサービスを
                // 束ねる合成ビュー（#656）。有効/無効は設定で随時変わるため毎回構築する。
                Ok(Arc::new(
                    crate::infrastructure::cloud_root_filesystem::CloudRootFileSystem::new(
                        self.cloud_fs.config_store(),
                    ),
                ))
            }

            VirtualPath::Physical(p)
                if p.to_string_lossy()
                    == crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH =>
            {
                // 「ピン留め」セクション見出し（`pinned://`）はユーザーがピン留めした
                // フォルダー一覧を束ねる合成ビュー（#657）。ピンは随時変わり得るため毎回構築する。
                Ok(Arc::new(
                    crate::infrastructure::pinned_root_filesystem::PinnedRootFileSystem::new(
                        self.cloud_fs.pinned_folder_manager(),
                    ),
                ))
            }

            VirtualPath::Physical(_) => Ok(self.local_fs.clone()),

            VirtualPath::Search { base, query } => {
                // 検索結果ロケーション（`search://{base}?q={term}`, #482）。
                // base 配下を再帰走査する疑似 FS を返す。クエリごとに状態が異なるため
                // 毎回構築する。MVP はローカルフォルダー基底のみ対応。
                // is_absolute() は疑似ルート（`onedrive-root://` 等の `://` 入り Physical）と
                // 相対パス（CWD 依存になる）の両方を弾く（pane_controller 等と同じイディオム）。
                match base.as_ref() {
                    VirtualPath::Physical(p) if p.is_absolute() => Ok(Arc::new(
                        crate::infrastructure::search_filesystem::SearchFileSystem::new(
                            self.local_fs.clone(),
                            p.clone(),
                            query.term.clone(),
                        ),
                    )),
                    other => Err(AppError::InvalidPath(format!(
                        "search:// supports only absolute local folders: {}",
                        other.to_string_lossy()
                    ))),
                }
            }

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
                    self.open_archive_fs(archive_path)?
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
                if self.cloud_fs.sharepoint().is_none()
                    && let Some(auth) = self.auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let sp_fs: Arc<dyn FileSystem> = Arc::new(
                        crate::infrastructure::sharepoint_filesystem::SharePointFileSystem::new(
                            auth.clone(),
                        ),
                    );
                    self.cloud_fs.set_sharepoint(Some(sp_fs));
                }

                self.cloud_fs.sharepoint().ok_or_else(|| {
                    AppError::SharePointError(
                        "SharePoint is not configured or not logged in".to_string(),
                    )
                })
            }

            VirtualPath::GoogleDrive { .. } => {
                if self.cloud_fs.google_drive().is_none()
                    && let Some(auth) = self.google_drive_auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let gd_fs: Arc<dyn FileSystem> = Arc::new(
                        crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem::new(
                            auth.clone(),
                        ),
                    );
                    self.cloud_fs.set_google_drive(Some(gd_fs));
                }

                self.cloud_fs.google_drive().ok_or_else(|| {
                    AppError::GoogleDriveError(
                        "Google Drive is not configured or not logged in".to_string(),
                    )
                })
            }
            VirtualPath::Dropbox { .. } => {
                if self.cloud_fs.dropbox().is_none()
                    && let Some(auth) = self.dropbox_auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let db_fs: Arc<dyn FileSystem> = Arc::new(
                        crate::infrastructure::dropbox_filesystem::DropboxFileSystem::new(
                            auth.clone(),
                        ),
                    );
                    self.cloud_fs.set_dropbox(Some(db_fs));
                }

                self.cloud_fs.dropbox().ok_or_else(|| {
                    AppError::DropboxError("Dropbox is not configured or not logged in".to_string())
                })
            }
            VirtualPath::Box { .. } => {
                if self.cloud_fs.box_storage().is_none()
                    && let Some(auth) = self.box_auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let box_fs: Arc<dyn FileSystem> = Arc::new(
                        crate::infrastructure::box_filesystem::BoxFileSystem::new(auth.clone()),
                    );
                    self.cloud_fs.set_box_storage(Some(box_fs));
                }

                self.cloud_fs.box_storage().ok_or_else(|| {
                    AppError::BoxError("Box is not configured or not logged in".to_string())
                })
            }

            VirtualPath::OneDrive { url } => {
                // URL でビジネス / 個人を判別する
                // 個人: onedrive.live.com, 1drv.ms（個人用短縮共有リンク）
                // ビジネス: {tenant}-my.sharepoint.com
                let is_personal = url.contains("onedrive.live.com") || url.contains("1drv.ms");

                if is_personal {
                    if self.cloud_fs.onedrive_personal().is_none()
                        && let Some(auth) = self.onedrive_personal_auth_service.as_ref()
                        && auth.is_authenticated()?
                    {
                        let odp_fs: Arc<dyn FileSystem> = Arc::new(
                            crate::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                                auth.clone(),
                                crate::infrastructure::onedrive_filesystem::OneDriveType::Personal,
                            ),
                        );
                        self.cloud_fs.set_onedrive_personal(Some(odp_fs));
                    }
                    self.cloud_fs.onedrive_personal().ok_or_else(|| {
                        AppError::OneDriveError(
                            "OneDrive Personal is not configured or not logged in".to_string(),
                        )
                    })
                } else {
                    if self.cloud_fs.onedrive_business().is_none()
                        && let Some(auth) = self.onedrive_business_auth_service.as_ref()
                        && auth.is_authenticated()?
                    {
                        let odb_fs: Arc<dyn FileSystem> = Arc::new(
                            crate::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                                auth.clone(),
                                crate::infrastructure::onedrive_filesystem::OneDriveType::Business,
                            ),
                        );
                        self.cloud_fs.set_onedrive_business(Some(odb_fs));
                    }
                    self.cloud_fs.onedrive_business().ok_or_else(|| {
                        AppError::OneDriveError(
                            "OneDrive for Business is not configured or not logged in".to_string(),
                        )
                    })
                }
            }
        }
    }

    // ─── テスト用インジェクション ────────────────────────────────────────────
    #[cfg(test)]
    pub fn inject_onedrive_personal_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_onedrive_personal(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_onedrive_business_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_onedrive_business(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_google_drive_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_google_drive(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_dropbox_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_dropbox(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_box_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_box_storage(Some(fs));
    }
}

/// 読み取りストリームの全バイトを、一時ディレクトリ内に `file_name` の名前で書き出し、
/// `(ディレクトリ guard, 書き出したファイルパス)` を返す。
///
/// アーカイブ provider の多くは `Seek` 可能な実体ファイルを要求し、tar/gz 系は
/// パスの拡張子から decoder を判定するため、元のファイル名（拡張子）を保持する必要がある。
/// `tempfile::NamedTempFile` は名前にランダム文字列が混ざり拡張子を保持できないため、
/// 一時ディレクトリを作りその中へ元の名前そのままで書き出す。
fn spill_to_temp(
    reader: &mut Box<dyn std::io::Read + Send>,
    file_name: &std::ffi::OsStr,
) -> Result<(tempfile::TempDir, PathBuf), AppError> {
    let dir = tempfile::tempdir()
        .map_err(|e| AppError::ArchiveError(format!("一時ディレクトリの作成に失敗: {e}")))?;
    let file_path = dir.path().join(file_name);
    let mut out = std::fs::File::create(&file_path)
        .map_err(|e| AppError::ArchiveError(format!("一時ファイルの作成に失敗: {e}")))?;
    std::io::copy(reader, &mut out)
        .map_err(|e| AppError::ArchiveError(format!("内側アーカイブの展開に失敗: {e}")))?;
    Ok((dir, file_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::auth::{
        AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage,
    };
    use crate::tests::mocks::archive_mock::{MockArchiveProvider, MockFactory};
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

    // ─── テスト用モック ────────────────────────────────────────────────────

    /// factory.create() の呼び出し回数を記録する ArchiveFileSystemFactory
    struct TrackingFactory {
        create_count: Arc<Mutex<usize>>,
    }

    impl crate::domain::archive_provider::ArchiveFileSystemFactory for TrackingFactory {
        fn create(
            &self,
            _: PathBuf,
            _: Arc<dyn ArchiveProvider>,
            _: Vec<tempfile::TempDir>,
        ) -> Arc<dyn FileSystem> {
            *self.create_count.lock().unwrap() += 1;
            Arc::new(MockFileSystem::new(vec![]))
        }

        fn clone_box(&self) -> Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory> {
            Box::new(TrackingFactory {
                create_count: self.create_count.clone(),
            })
        }
    }

    struct MockProvider {
        token: AuthToken,
    }

    impl AuthTokenProvider for MockProvider {
        fn login(&self, _: &AuthConfig, _: Option<isize>) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }
        fn refresh(&self, _: &AuthConfig, _: &str) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }
    }

    #[derive(Default)]
    struct MockStorage {
        stored: Mutex<Option<AuthToken>>,
    }

    impl TokenStorage for MockStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }
        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }
        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            Ok(())
        }
    }

    fn make_auth_service(logged_in: bool) -> Arc<AuthService> {
        let token = AuthToken {
            access_token: "test-token".to_string(),
            refresh_token: Some("refresh".to_string()),
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: "test-tenant".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(MockProvider { token }),
            Arc::new(MockStorage::default()),
            config,
        );
        if logged_in {
            svc.start_login(None).unwrap();
        }
        Arc::new(svc)
    }

    /// shell_fs には "::{GUID}" パスが存在するものとして構築する
    fn make_router(sharepoint_fs: Option<Arc<dyn FileSystem>>) -> FileSystemRouter {
        let local_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![
            "::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}",
        ]));
        let cloud_fs = Arc::new(super::CloudFileSystems::new());
        cloud_fs.set_sharepoint(sharepoint_fs);
        FileSystemRouter::new(
            local_fs,
            shell_fs,
            cloud_fs,
            None,
            None,
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider)],
        )
    }

    fn dummy_physical() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from("C:\\"))
    }

    // ─── Physical ─────────────────────────────────────────────────────────

    #[test]
    fn physical_returns_local_fs() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("C:\\Users"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &local));
    }

    // ─── セクション疑似ルート（#656） ─────────────────────────────────────

    #[test]
    fn drives_root_returns_pseudo_fs_listing_local_drives() {
        use crate::domain::file_system::collect_directory;
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("drives://"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        // local_fs そのものではなく疑似 FS が返り、ローカルドライブを列挙する。
        assert!(!Arc::ptr_eq(&result, &local));
        let items = collect_directory(result.as_ref(), Path::new("drives://")).unwrap();
        // 名前はボリュームラベル付きシェル表示名（環境依存）のためパスで検証する。
        let paths: Vec<String> = items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect();
        assert_eq!(paths, vec!["C:\\"]);
    }

    #[test]
    fn cloud_root_returns_pseudo_fs_empty_without_config() {
        use crate::domain::file_system::collect_directory;
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("cloud://"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(!Arc::ptr_eq(&result, &local));
        // ConfigStore 未投入＝既定設定（全サービス無効、#639）は空リスティング。
        let items = collect_directory(result.as_ref(), Path::new("cloud://")).unwrap();
        assert!(items.is_empty());
    }

    // ─── Shell ────────────────────────────────────────────────────────────

    #[test]
    fn shell_existing_returns_shell_fs() {
        // ローカルにArcを保持してptr_eqで実体同一性を確認する
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let shell_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![
            "::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}",
        ]));
        let mut router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs.clone(),
            Arc::new(super::CloudFileSystems::new()),
            None,
            None,
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider)],
        );
        let shell_path = VirtualPath::Shell("::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}".to_string());
        let result = router
            .resolve(&shell_path, &local_fs, &dummy_physical())
            .unwrap();
        assert!(Arc::ptr_eq(&result, &shell_fs));
    }

    #[test]
    fn shell_missing_returns_path_not_found() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let shell_path = VirtualPath::Shell("::{NONEXISTENT}".to_string());
        let err = router
            .resolve(&shell_path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::PathNotFound(_)));
    }

    // ─── Archive ──────────────────────────────────────────────────────────

    #[test]
    fn archive_new_creates_fs() {
        // TrackingFactory で factory.create() が実際に1回呼ばれることを検証する
        let create_count = Arc::new(Mutex::new(0usize));
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut router = FileSystemRouter::new(
            local_fs.clone(),
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            None,
            None,
            None,
            None,
            None,
            None,
            Box::new(TrackingFactory {
                create_count: create_count.clone(),
            }),
            vec![Arc::new(MockArchiveProvider)],
        );
        // internal_path を空にすることで MockFileSystem::exists() が true を返す
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("archive.zip"))),
            internal_path: PathBuf::new(),
        };
        router.resolve(&path, &local_fs, &dummy_physical()).unwrap();
        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "factory.create() は1回だけ呼ばれるべき"
        );
    }

    #[test]
    fn archive_same_path_reuses_current_fs() {
        let archive_path = Box::new(VirtualPath::Physical(PathBuf::from("archive.zip")));
        let mut router = make_router(None);
        let archive_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let current_path = VirtualPath::Archive {
            archive_path: archive_path.clone(),
            internal_path: PathBuf::new(),
        };
        let target_path = VirtualPath::Archive {
            archive_path: archive_path.clone(),
            internal_path: PathBuf::new(),
        };
        // current_fs として archive_fs を渡す → 同じアーカイブなので再利用される
        let result = router
            .resolve(&target_path, &archive_fs, &current_path)
            .unwrap();
        assert!(Arc::ptr_eq(&result, &archive_fs));
    }

    #[test]
    fn archive_no_provider_returns_error() {
        let mut router = make_router(None);
        let local = router.local_fs();
        // .rar は MockArchiveProvider が未対応
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("archive.rar"))),
            internal_path: PathBuf::new(),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::ArchiveError(_)));
    }

    // ─── SharePoint ───────────────────────────────────────────────────────

    #[test]
    fn sharepoint_pre_injected_returns_fs() {
        let mock_sp: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut router = make_router(Some(mock_sp.clone()));
        let local = router.local_fs();
        let path = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &mock_sp));
    }

    #[test]
    fn sharepoint_not_configured_returns_error() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::SharePointError(_)));
    }

    #[test]
    fn sharepoint_unauthenticated_returns_error() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs,
            Arc::new(super::CloudFileSystems::new()),
            Some(make_auth_service(false)), // 未ログイン
            None,
            None,
            None,
            None,
            None,
            Box::new(MockFactory),
            vec![],
        );
        let path = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let err = router
            .resolve(&path, &(local_fs as Arc<dyn FileSystem>), &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::SharePointError(_)));
    }

    // ─── OneDrive ─────────────────────────────────────────────────────────

    #[test]
    fn onedrive_personal_injected_returns_fs() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let mock_od: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        router.inject_onedrive_personal_fs(mock_od.clone());
        let path = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents/folder".to_string(),
        };
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &mock_od));
    }

    #[test]
    fn onedrive_business_injected_returns_fs() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let mock_od: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        router.inject_onedrive_business_fs(mock_od.clone());
        let path = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &mock_od));
    }

    #[test]
    fn onedrive_personal_unauthenticated_returns_error() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::OneDriveError(_)));
    }

    #[test]
    fn onedrive_business_unauthenticated_returns_error() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::OneDriveError(_)));
    }

    // ─── Google Drive ─────────────────────────────────────────────────────

    #[test]
    fn google_drive_injected_returns_fs() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let mock_gd: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        router.inject_google_drive_fs(mock_gd.clone());
        let path = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &mock_gd));
    }

    #[test]
    fn google_drive_unauthenticated_returns_error() {
        let mut router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("expected error");
        assert!(matches!(err, AppError::GoogleDriveError(_)));
    }

    // ─── 共有ホルダー（CloudFileSystems）─────────────────────────────────────

    #[test]
    fn shared_cloud_fs_resolves_same_instance_across_routers() {
        // 2 つのルーター（= 2 ペイン相当）が同じ CloudFileSystems を共有すると、
        // 同一アカウントはどちらからでも同一 Arc に解決される（Arc::ptr_eq が true）。
        // これにより別ペインの同一クラウドフォルダーでも UI の同一フォルダー判定や
        // ネイティブ転送可否が正しく働く（Issue #456 / PR #460 のレビュー指摘対応）。
        let cloud_fs = Arc::new(super::CloudFileSystems::new());
        let mock_gd: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        cloud_fs.set_google_drive(Some(mock_gd.clone()));

        let make_shared_router = || {
            FileSystemRouter::new(
                Arc::new(MockFileSystem::new(vec!["C:\\"])),
                Arc::new(MockFileSystem::new(vec![])),
                cloud_fs.clone(),
                None,
                None,
                None,
                None,
                None,
                None,
                Box::new(MockFactory),
                vec![Arc::new(MockArchiveProvider)],
            )
        };
        let mut router_a = make_shared_router();
        let mut router_b = make_shared_router();
        let local = router_a.local_fs();
        let path = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };

        let a = router_a.resolve(&path, &local, &dummy_physical()).unwrap();
        let b = router_b.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(
            Arc::ptr_eq(&a, &b),
            "共有ホルダー経由なら同一アカウントは別ルーターでも同一インスタンスに解決されるべき"
        );
        assert!(Arc::ptr_eq(&a, &mock_gd));
    }
}
