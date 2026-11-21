use super::CloudFileSystems;
use super::scheme_provider::{ResolveContext, SchemeProvider, build_scheme_providers};
use crate::application::auth_services::AuthServices;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::sync::Arc;

/// Selects the appropriate `FileSystem` implementation according to the kind of path. Resolution
/// from scheme to FS is delegated to the registry of [`SchemeProvider`]s (#691). Adding a
/// FileSystem is completed with one provider implementation + registration in
/// `build_scheme_providers`.
pub struct FileSystemRouter {
    local_fs: Arc<dyn FileSystem>,
    /// Held so that test injection (`inject_*`) can fill the slots directly.
    #[cfg(test)]
    cloud_fs: Arc<CloudFileSystems>,
    /// Scheme resolution providers (evaluated by first match).
    providers: Vec<Arc<dyn SchemeProvider>>,
    /// The per-location resolution port (#2138). It can be taken out with `location_resolver()`.
    location_resolver: Arc<dyn LocationFileSystemResolver>,
}

impl FileSystemRouter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        s3_connections: Arc<S3Connections>,
        seafile_connections: Arc<SeafileConnections>,
        mega_connections: Arc<MegaConnections>,
        wpd_devices: Arc<WpdDevices>,
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        #[cfg(test)]
        let cloud_fs_for_inject = cloud_fs.clone();
        let (scheme_providers, location_resolver) = build_scheme_providers(
            local_fs.clone(),
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            archive_fs_factory,
            providers,
        );
        Self {
            local_fs,
            #[cfg(test)]
            cloud_fs: cloud_fs_for_inject,
            providers: scheme_providers,
            location_resolver,
        }
    }

    pub fn local_fs(&self) -> Arc<dyn FileSystem> {
        self.local_fs.clone()
    }

    /// The per-location resolution port (#652 / #1318 / #2138). It is `Send + Sync`, so it can be
    /// carried out to a background thread. It holds no current-location context (same as
    /// [`resolve_initial`](Self::resolve_initial)).
    pub fn location_resolver(&self) -> Arc<dyn LocationFileSystemResolver> {
        self.location_resolver.clone()
    }

    /// Returns the `FileSystem` implementation for a path. Evaluates the registered
    /// [`SchemeProvider`]s by **first match**. For the reuse judgment of the archive FS,
    /// `current_fs` and `current_path` are passed as a [`ResolveContext`].
    pub fn resolve(
        &self,
        path: &VirtualPath,
        current_fs: &Arc<dyn FileSystem>,
        current_path: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_in(path, Some((current_fs, current_path)))
    }

    /// Resolution **at a time when there is no current location yet** (creation of a `Navigator`)
    /// (#1199).
    ///
    /// Do not pass "the resolution target itself" as the current location to
    /// [`resolve`](Self::resolve). An archive has the reuse condition "do not rebuild the FS if the
    /// current location is the same archive", so only the path matches, the condition holds, and
    /// the current FS, which is not yet the FS of that archive (at creation time, `local_fs`), is
    /// returned as is. As a result, a tab whose start path is an archive goes to look inside the
    /// archive with the local FS and always ends with `Path does not exist in the archive`
    /// (`アーカイブ内にパスが存在しません`).
    pub fn resolve_initial(&self, path: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_in(path, None)
    }

    /// Whether the item `path` points to is **actually an archive file** (#1199).
    ///
    /// A predicate passed so that, when an argv / IPC path is decomposed with
    /// [`VirtualPath::from_physical_resolving_archives`], whether "it is fine to enter beyond this
    /// component as an archive" can be checked against the real thing. The judgment is delegated to
    /// the [`SchemeProvider`] that owns the path's scheme (physical uses `local_fs`; inside an
    /// archive uses the entry kind of the parent archive).
    pub fn is_archive_file(&self, path: &VirtualPath) -> bool {
        self.providers
            .iter()
            .find(|provider| provider.supports(path))
            .is_some_and(|provider| provider.is_archive_file(path))
    }

    /// The common body of [`resolve`](Self::resolve) / [`resolve_initial`](Self::resolve_initial).
    fn resolve_in(
        &self,
        path: &VirtualPath,
        current: Option<(&Arc<dyn FileSystem>, &VirtualPath)>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // **An unresolved stand-in is not passed as "the FS of the current location"** (#1802). A
        // provider with a reuse condition (archive) returns the FS of `ctx.current` as is if the
        // current location is the same archive. If a stand-in sits there, **the stand-in is
        // returned instead of the real FS**, and no operation can open it afterwards — in a tab
        // restored from an archive that needs a key, even after entering the correct password, the
        // retry's `resolve` returns the stand-in, `exists()` is false, and it ends with
        // `PathNotFound` (PR#1807 review P2).
        //
        // The judgment is placed in this one place. `prepare_set_path` / `prepare_go_back` /
        // `prepare_go_forward` / `set_path` / `resolve_fs` all gather here, so handling each entry
        // point separately would miss one when entry points increase (same type as #1672).
        let current = current.filter(|(fs, _)| fs.unresolved_cause().is_none());
        let ctx = ResolveContext { current };
        for provider in &self.providers {
            if provider.supports(path) {
                return provider.resolve(path, &ctx);
            }
        }
        Err(AppError::InvalidPath(
            format!("No scheme provider for path: {}", path.to_string_lossy()).into(),
        ))
    }

    // --- Test injection ------------------------------------------------
    #[cfg(test)]
    pub fn inject_onedrive_personal_fs(&self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_onedrive_personal(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_onedrive_business_fs(&self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_onedrive_business(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_google_drive_fs(&self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_google_drive(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_dropbox_fs(&self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_dropbox(Some(fs));
    }

    #[cfg(test)]
    pub fn inject_box_fs(&self, fs: Arc<dyn FileSystem>) {
        self.cloud_fs.set_box_storage(Some(fs));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::auth_service::AuthService;
    use crate::domain::auth::{
        AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage,
    };
    use crate::tests::mocks::archive_mock::{MockArchiveProvider, MockFactory};
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

    /// The parsing name of the Control Panel (category view). **Use a CLSID that really exists**
    /// (#1572).
    ///
    /// This is a `MockFileSystem`, so the test passes with any string, but when writing a shell
    /// parsing name, use one that exists. Formerly a nonexistent CLSID
    /// `::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}` was placed here, and as a result of the in-app
    /// investigation of #1564 throwing this value as is at the shell, a wrong defect, "the Control
    /// Panel cannot be enumerated" (#1572), was filed. What was actually failing was
    /// `SHCreateItemFromParsingName` (`E_INVALIDARG`), and with the real CLSID it enumerates 9
    /// items normally.
    const CONTROL_PANEL: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";

    // --- Test mocks ----------------------------------------------------

    /// An ArchiveFileSystemFactory that records the number of calls to factory.create()
    struct TrackingFactory {
        create_count: Arc<Mutex<usize>>,
    }

    impl crate::domain::archive_provider::ArchiveFileSystemFactory for TrackingFactory {
        fn create(
            &self,
            _: PathBuf,
            _: Arc<dyn ArchiveProvider>,
            _: Vec<tempfile::TempDir>,
            _: Option<crate::domain::archive_identity::ArchiveIdentity>,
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

    /// A factory that returns a fixed FS as the archive FS to be created. For tests that want to
    /// build the kind of an entry inside an archive (`get_item`).
    struct FixedFsFactory(Arc<MockFileSystem>);

    impl crate::domain::archive_provider::ArchiveFileSystemFactory for FixedFsFactory {
        fn create(
            &self,
            _: PathBuf,
            _: Arc<dyn ArchiveProvider>,
            _: Vec<tempfile::TempDir>,
            _: Option<crate::domain::archive_identity::ArchiveIdentity>,
        ) -> Arc<dyn FileSystem> {
            self.0.clone()
        }

        fn clone_box(&self) -> Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory> {
            Box::new(FixedFsFactory(self.0.clone()))
        }
    }

    struct MockProvider {
        token: AuthToken,
    }

    impl AuthTokenProvider for MockProvider {
        fn login(&self, _: &AuthConfig, _: Option<isize>) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }
        fn refresh(
            &self,
            _: &AuthConfig,
            _: &str,
        ) -> Result<AuthToken, crate::domain::auth::RefreshError> {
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

    /// Built on the assumption that a "::{GUID}" path exists in shell_fs
    fn make_router(sharepoint_fs: Option<Arc<dyn FileSystem>>) -> FileSystemRouter {
        let local_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![CONTROL_PANEL]));
        let cloud_fs = Arc::new(super::CloudFileSystems::new());
        cloud_fs.set_sharepoint(sharepoint_fs);
        FileSystemRouter::new(
            local_fs,
            shell_fs,
            cloud_fs,
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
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
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("C:\\Users"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &local));
    }

    // --- Unsupported scheme (#1302) -------------------------------------

    /// A `scheme://` that matches none of the known schemes stops before falling to the local FS.
    ///
    /// If it fell, it would be rejected by the Win32 file name rules (`:` is a forbidden character)
    /// and become an "Invalid file name" (`無効なファイル名です`) that **does not mention that the input was
    /// a URL**. The point is to check **that it is an error of this type**, not that it is not
    /// `Ok(local_fs)`; checking only the latter cannot be told apart from a different failure at a
    /// later stage.
    #[test]
    fn unknown_scheme_is_rejected_before_reaching_the_local_filesystem() {
        let router = make_router(None);
        let local = router.local_fs();
        for (input, scheme) in [
            ("dropbox://home", "dropbox://"),
            ("foo://bar", "foo://"),
            ("ms-excel://ofe/open", "ms-excel://"),
        ] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let err = router
                .resolve(&path, &local, &dummy_physical())
                .err()
                .unwrap_or_else(|| panic!("{input} must not be resolvable"));
            assert!(
                matches!(&err, AppError::UnsupportedScheme(s) if s == scheme),
                "{input} should be explained as an unsupported scheme. got {err:?}"
            );
        }
    }

    /// An `https://` that is none of the supported clouds is explained as a **URL**, not as a
    /// scheme. https itself is used by SharePoint / OneDrive / Dropbox, so "This scheme is not
    /// supported: https://" (`このスキームには対応していません: https://`) is contrary to fact.
    #[test]
    fn unrecognized_https_url_is_reported_as_an_unsupported_url() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("https://example.com/docs"));
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("an unsupported URL cannot be resolved");
        assert!(
            matches!(&err, AppError::UnsupportedUrl(u) if u == "https://example.com/docs"),
            "got {err:?}"
        );
    }

    /// Local path forms are not caught up in it (#1302). Drive letters, UNC, and in-archive paths
    /// in native notation are still routed to the local FS as before.
    #[test]
    fn local_path_forms_still_resolve_to_the_local_filesystem() {
        let router = make_router(None);
        let local = router.local_fs();
        for input in [
            r"C:\Users",
            "C://Windows",
            r"\\server\share\folder",
            r"C:\work\src.zip\docs",
        ] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let result = router
                .resolve(&path, &local, &dummy_physical())
                .unwrap_or_else(|e| panic!("{input} should be routed to the local FS: {e:?}"));
            assert!(Arc::ptr_eq(&result, &local), "input={input}");
        }
    }

    /// A server-only `\\h` (#1489) is resolved to the share list FS rather than the local FS, and
    /// `\\h\s` and below remain the local FS as before.
    #[test]
    fn router_routes_bare_server_to_server_fs() {
        use crate::domain::file_system::collect_directory;
        let router = make_router(None);
        let local = router.local_fs();

        for input in [r"\\h", r"\\h\", "//h"] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let fs = router
                .resolve(&path, &local, &dummy_physical())
                .unwrap_or_else(|e| panic!("{input} should be resolvable: {e:?}"));
            assert!(!Arc::ptr_eq(&fs, &local), "{input} fell to the local FS");
            // The share list FS rejects anything outside its own root (`\\h\s`). The local Mock
            // lets it through.
            assert!(
                collect_directory(fs.as_ref(), Path::new(r"\\h\s")).is_err(),
                "{input}: the resolution target is not the share list FS"
            );
        }

        for input in [r"\\h\s", r"\\h\s\sub"] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let fs = router.resolve(&path, &local, &dummy_physical()).unwrap();
            assert!(Arc::ptr_eq(&fs, &local), "{input} stays the local FS");
        }
    }

    /// **No registered scheme is caught up in the unsupported judgment** (#1302).
    ///
    /// The unsupported judgment holds by the **order** of "a `scheme://` that has passed through
    /// all the pseudo roots". Since it has no list of known schemes, if the order breaks or a new
    /// pseudo root is inserted after `UnsupportedSchemeProvider`, it starts calling a supported
    /// scheme unsupported. The targets are generated from the unified registry
    /// ([`scheme_descriptors`]), so this test follows automatically when schemes increase.
    ///
    /// A cloud that is not signed in fails to resolve here, but that is an error of a different
    /// kind (`SharePointError` etc.), so what is checked is limited to **not being an unsupported
    /// scheme / URL**.
    #[test]
    fn every_registered_scheme_escapes_the_unsupported_guard() {
        use crate::application::navigator::scheme_descriptors;
        use crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX;

        let router = make_router(None);
        let local = router.local_fs();

        let mut targets: Vec<(String, VirtualPath)> = scheme_descriptors()
            .into_iter()
            .map(|d| {
                let vpath = match d.root_vpath {
                    Some(f) => f(),
                    None => VirtualPath::Physical(PathBuf::from(d.root_path)),
                };
                (d.root_path.to_string(), vpath)
            })
            .collect();
        assert!(!targets.is_empty(), "no scheme is registered at all");
        // A site node is a prefix, not a root, so it cannot be generated from the registry.
        let site = format!("{SHAREPOINT_SITE_PREFIX}https://contoso.sharepoint.com/sites/Team");
        targets.push((site.clone(), VirtualPath::Physical(PathBuf::from(&site))));

        for (label, vpath) in targets {
            if let Err(err) = router.resolve(&vpath, &local, &dummy_physical()) {
                assert!(
                    !matches!(
                        err,
                        AppError::UnsupportedScheme(_) | AppError::UnsupportedUrl(_)
                    ),
                    "{label} is a supported scheme but was rejected as unsupported: {err:?}"
                );
            }
        }
    }

    // --- Section pseudo roots (#656) -----------------------------------

    #[test]
    fn drives_root_returns_pseudo_fs_listing_local_drives() {
        use crate::domain::file_system::collect_directory;
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("drives://"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        // Not local_fs itself but a pseudo FS is returned, and it enumerates the local drives.
        assert!(!Arc::ptr_eq(&result, &local));
        let items = collect_directory(result.as_ref(), Path::new("drives://")).unwrap();
        // The name is the shell display name with a volume label (environment-dependent), so it is
        // verified by path.
        let paths: Vec<String> = items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect();
        assert_eq!(paths, vec!["C:\\"]);
    }

    #[test]
    fn cloud_root_returns_pseudo_fs_empty_without_config() {
        use crate::domain::file_system::collect_directory;
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("cloud://"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(!Arc::ptr_eq(&result, &local));
        // Without ConfigStore injected = default settings (all services disabled, #639) gives an
        // empty listing.
        let items = collect_directory(result.as_ref(), Path::new("cloud://")).unwrap();
        assert!(items.is_empty());
    }

    // --- Cloud pseudo roots (#608 / #609) -------------------------------- These are special
    // strings of `Physical`, and are evaluated before the catch-all Local (first match of the
    // registry). Confirm that a dedicated pseudo FS is returned without falling back to Local.

    #[test]
    fn onedrive_root_returns_pseudo_fs_not_local() {
        use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        // The OneDrive root pseudo FS is returned, not the Local fallback.
        assert!(!Arc::ptr_eq(&result, &local));
    }

    #[test]
    fn sharepoint_root_returns_pseudo_fs_not_local() {
        use crate::infrastructure::sharepoint_root_filesystem::{
            SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
        };
        let router = make_router(None);
        let local = router.local_fs();
        // Confirm both the top node and a site node (`sharepoint-site://{url}`).
        for p in [
            SHAREPOINT_ROOT_PATH.to_string(),
            format!("{SHAREPOINT_SITE_PREFIX}https://contoso.sharepoint.com/sites/Team"),
        ] {
            let path = VirtualPath::Physical(PathBuf::from(&p));
            let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
            assert!(
                !Arc::ptr_eq(&result, &local),
                "{p} should be resolved to a pseudo FS"
            );
        }
    }

    // ─── Shell ────────────────────────────────────────────────────────────

    #[test]
    fn shell_existing_returns_shell_fs() {
        // Hold the Arc locally and confirm entity identity with ptr_eq
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let shell_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![CONTROL_PANEL]));
        let router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs.clone(),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider)],
        );
        let shell_path = VirtualPath::Shell(CONTROL_PANEL.to_string());
        let result = router
            .resolve(&shell_path, &local_fs, &dummy_physical())
            .unwrap();
        assert!(Arc::ptr_eq(&result, &shell_fs));
    }

    #[test]
    fn shell_missing_returns_path_not_found() {
        let router = make_router(None);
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
        // Verify with TrackingFactory that factory.create() is actually called once
        let create_count = Arc::new(Mutex::new(0usize));
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let router = FileSystemRouter::new(
            local_fs.clone(),
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(TrackingFactory {
                create_count: create_count.clone(),
            }),
            vec![Arc::new(MockArchiveProvider)],
        );
        // Making internal_path empty makes MockFileSystem::exists() return true
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("archive.zip"))),
            internal_path: PathBuf::new(),
        };
        router.resolve(&path, &local_fs, &dummy_physical()).unwrap();
        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "factory.create() should be called only once"
        );
    }

    #[test]
    fn archive_same_path_reuses_current_fs() {
        let archive_path = Box::new(VirtualPath::Physical(PathBuf::from("archive.zip")));
        let router = make_router(None);
        let archive_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let current_path = VirtualPath::Archive {
            archive_path: archive_path.clone(),
            internal_path: PathBuf::new(),
        };
        let target_path = VirtualPath::Archive {
            archive_path: archive_path.clone(),
            internal_path: PathBuf::new(),
        };
        // Pass archive_fs as current_fs -> it is the same archive, so it is reused
        let result = router
            .resolve(&target_path, &archive_fs, &current_path)
            .unwrap();
        assert!(Arc::ptr_eq(&result, &archive_fs));
    }

    /// **An unresolved stand-in is not reused** (#1802 / PR#1807 review P2).
    ///
    /// A tab that had an archive open that needs a key is restored holding an
    /// [`UnresolvedFileSystem`] because `resolve` returns `ArchivePasswordRequired`. If it is
    /// passed as is as the FS of the current location, the reuse condition pointing at the same
    /// archive holds and **the stand-in is returned instead of the real FS**. The stand-in's
    /// `exists()` is always false, so afterwards it becomes `PathNotFound` — **it cannot be
    /// reopened even after entering the correct password**. The retry after asking for the key goes
    /// through this `resolve`, so unless it is blocked here the prompt of #1397 becomes
    /// meaningless.
    ///
    /// [`UnresolvedFileSystem`]: crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem
    #[test]
    fn archive_same_path_does_not_reuse_an_unresolved_placeholder() {
        use crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem;

        let create_count = Arc::new(Mutex::new(0usize));
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let router = FileSystemRouter::new(
            local_fs.clone(),
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(TrackingFactory {
                create_count: create_count.clone(),
            }),
            vec![Arc::new(MockArchiveProvider)],
        );
        let archive_path = Box::new(VirtualPath::Physical(PathBuf::from("archive.zip")));
        let inside = VirtualPath::Archive {
            archive_path: archive_path.clone(),
            internal_path: PathBuf::new(),
        };
        // A stand-in sitting at the current location while still "needing a key and unable to
        // open".
        let placeholder: Arc<dyn FileSystem> = Arc::new(UnresolvedFileSystem::new(
            AppError::ArchivePasswordRequired("archive.zip".to_string()),
        ));

        let result = router
            .resolve(&inside, &placeholder, &inside)
            .expect("it should open after the key is deposited");

        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "the stand-in was reused and the archive was not reopened"
        );
        assert!(
            !Arc::ptr_eq(&result, &placeholder),
            "the stand-in is returned as is (no operation can open it afterwards)"
        );
        assert!(
            result.unresolved_cause().is_none(),
            "what came back is not the real FS but still unresolved"
        );
    }

    /// **A resolution with no current location (at creation time) creates an FS even with the same
    /// path** (#1199).
    ///
    /// If `resolve()` is passed "the resolution target itself" as the current location, the reuse
    /// condition that looks only at the path holds, and the current FS, which is not yet the FS of
    /// that archive (at creation time `local_fs`), is returned. `resolve_initial()` structurally
    /// prevents that mix-up.
    #[test]
    fn archive_initial_resolution_creates_fs_instead_of_reusing_current() {
        let create_count = Arc::new(Mutex::new(0usize));
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let router = FileSystemRouter::new(
            local_fs.clone(),
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(TrackingFactory {
                create_count: create_count.clone(),
            }),
            vec![Arc::new(MockArchiveProvider)],
        );
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("archive.zip"))),
            internal_path: PathBuf::new(),
        };

        let result = router.resolve_initial(&path).expect("should be resolvable");

        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "there is no current location, so the archive FS should be created"
        );
        assert!(
            !Arc::ptr_eq(&result, &local_fs),
            "local_fs must not be reused (it would look inside the archive with the local FS)"
        );
    }

    /// **A "directory with an archive extension" inside an archive is not an archive file**
    /// (PR#1205 review comment). A directory named `assets.zip/` can be created inside a ZIP. If
    /// this is made true by the extension alone, the argv decomposition builds a nested archive
    /// that does not exist, and **a path that opens from the list can no longer be opened only from
    /// argv**.
    #[test]
    fn archive_entry_that_is_a_directory_is_not_an_archive_file() {
        let inner_fs = Arc::new(MockFileSystem::new(vec![]));
        inner_fs.mark_as_dir(PathBuf::from("assets.zip"));
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let router = FileSystemRouter::new(
            local_fs,
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(FixedFsFactory(inner_fs)),
            vec![Arc::new(MockArchiveProvider)],
        );
        let outer = Box::new(VirtualPath::Physical(PathBuf::from("outer.zip")));

        assert!(
            !router.is_archive_file(&VirtualPath::Archive {
                archive_path: outer.clone(),
                internal_path: PathBuf::from("assets.zip"),
            }),
            "a directory inside the outer archive must not be regarded as a nested archive"
        );
        assert!(
            router.is_archive_file(&VirtualPath::Archive {
                archive_path: outer,
                internal_path: PathBuf::from("inner.zip"),
            }),
            "even with the same name, if it is not a directory it can be entered as a nested archive"
        );
    }

    /// On the physical side, only "a **file** that exists and has an archive extension" is true. A
    /// directory named `foo.zip` and a nonexistent path are false (#1199).
    #[test]
    fn physical_archive_file_requires_a_real_file() {
        let local_fs = Arc::new(MockFileSystem::new(vec![
            "C:\\work\\src.zip",
            "C:\\work\\bundle.zip",
            "C:\\work\\notes.txt",
        ]));
        local_fs.mark_as_dir(PathBuf::from("C:\\work\\bundle.zip"));
        let router = FileSystemRouter::new(
            local_fs,
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider)],
        );

        let probe = |p: &str| router.is_archive_file(&VirtualPath::Physical(PathBuf::from(p)));
        assert!(probe("C:\\work\\src.zip"), "an archive file that exists");
        assert!(
            !probe("C:\\work\\bundle.zip"),
            "false if it is a directory even with an archive extension"
        );
        assert!(!probe("C:\\work\\notes.txt"), "not an archive extension");
    }

    /// An archive on a host judged unreachable is not looked up and is not an archive (#3171):
    /// the lookup runs on the UI thread and blocks for about 21 seconds there. A reachable or
    /// undecided host is looked up as before.
    ///
    /// Fails when: the reachability guard in `LocalSchemeProvider::is_archive_file` is removed
    /// (the unreachable case finds the file and returns `true`), or it is applied to every verdict
    /// (the reachable case returns `false`).
    #[test]
    fn physical_archive_on_an_unreachable_host_is_not_looked_up() {
        use crate::infrastructure::network_reachability::{Reachability, with_probe_override};
        let archive = r"\\10.255.255.1\share\a.zip";
        let router = FileSystemRouter::new(
            Arc::new(MockFileSystem::new(vec![archive])),
            Arc::new(MockFileSystem::new(vec![])),
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider)],
        );
        let path = VirtualPath::Physical(PathBuf::from(archive));
        let probe = |reach: Reachability| {
            with_probe_override(move |_| reach, || router.is_archive_file(&path))
        };

        assert!(
            !probe(Reachability::Unreachable),
            "an unreachable host is not looked up"
        );
        assert!(
            probe(Reachability::Reachable),
            "a reachable host is looked up as before"
        );
        assert!(
            probe(Reachability::Unknown),
            "an undecided host is looked up as before"
        );
    }

    #[test]
    fn archive_no_provider_returns_error() {
        let router = make_router(None);
        let local = router.local_fs();
        // .rar is unsupported by MockArchiveProvider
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
        let router = make_router(Some(mock_sp.clone()));
        let local = router.local_fs();
        let path = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(Arc::ptr_eq(&result, &mock_sp));
    }

    #[test]
    fn sharepoint_not_configured_returns_error() {
        let router = make_router(None);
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
        let mut auth_services = AuthServices::new();
        auth_services.insert(ServiceType::SharePoint, make_auth_service(false)); // not signed in
        let router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs,
            Arc::new(super::CloudFileSystems::new()),
            Arc::new(auth_services),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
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
        let router = make_router(None);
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
        let router = make_router(None);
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
        let router = make_router(None);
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
        let router = make_router(None);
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
        let router = make_router(None);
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
        let router = make_router(None);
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

    // --- Shared holder (CloudFileSystems) ---------------------------------

    #[test]
    fn shared_cloud_fs_resolves_same_instance_across_routers() {
        // When two routers (= equivalent to 2 panes) share the same CloudFileSystems, the same
        // account resolves to the same Arc from either (Arc::ptr_eq is true). This makes the UI's
        // same-folder judgment and the native transfer eligibility work correctly even for the same
        // cloud folder in different panes (response to the review comment of Issue #456 / PR #460).
        let cloud_fs = Arc::new(super::CloudFileSystems::new());
        let mock_gd: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        cloud_fs.set_google_drive(Some(mock_gd.clone()));

        let make_shared_router = || {
            FileSystemRouter::new(
                Arc::new(MockFileSystem::new(vec!["C:\\"])),
                Arc::new(MockFileSystem::new(vec![])),
                cloud_fs.clone(),
                Arc::new(AuthServices::new()),
                SftpConnections::for_test(),
                FtpConnections::for_test(),
                WebDavConnections::for_test(),
                S3Connections::for_test(),
                crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
                crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
                crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
                Box::new(MockFactory),
                vec![Arc::new(MockArchiveProvider)],
            )
        };
        let router_a = make_shared_router();
        let router_b = make_shared_router();
        let local = router_a.local_fs();
        let path = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };

        let a = router_a.resolve(&path, &local, &dummy_physical()).unwrap();
        let b = router_b.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(
            Arc::ptr_eq(&a, &b),
            "via the shared holder, the same account should resolve to the same instance even in different routers"
        );
        assert!(Arc::ptr_eq(&a, &mock_gd));
    }

    // --- WebDAV (#870) ----------------------------------------------

    /// `davs://` / `webdav://` are routed to the WebDAV provider.
    ///
    /// Resolving an unconnected endpoint fails, but the kind of failure tells the judgment: if it
    /// reached the provider, it is [`AppError::ConnectionNotRegistered`] (= a state that should
    /// guide the user to the connection dialog), and if it matches no provider, it becomes
    /// [`AppError::InvalidPath`].
    #[test]
    fn webdav_dispatches_to_webdav_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        for secure in [true, false] {
            let path = VirtualPath::WebDav {
                host: "cloud.example.com".to_string(),
                port: if secure { 443 } else { 80 },
                user: "alice".to_string(),
                path: "/dav".to_string(),
                secure,
            };
            let err = router
                .resolve(&path, &local, &dummy_physical())
                .err()
                .expect("an unconnected endpoint cannot be resolved");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "should have reached the WebDAV provider (secure={secure}). got {err:?}"
            );
        }
    }

    // --- Base resolution of search (search://) (#652) -----------------------

    /// A `search://` based on a cloud folder is traversed with that service's FS.
    ///
    /// The search backend resolves the base FS by **going back to this registry**. If the wiring is
    /// cut, it falls to "Search is not available in this location", so this also checks that
    /// results are returned.
    #[test]
    fn search_with_cloud_base_walks_the_cloud_filesystem() {
        use crate::domain::file_system::{FileItem, FileType, collect_directory};
        use crate::domain::virtual_path::SearchQuery;

        let base_url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let cloud = Arc::new(MockFileSystem::new(vec![]));
        cloud.set_directory_listing(
            PathBuf::from(base_url),
            vec![
                FileItem::new(
                    "report.txt".to_string(),
                    PathBuf::from(format!("{base_url}/report.txt")),
                    FileType::File,
                    1,
                    None,
                    0,
                ),
                FileItem::new(
                    "notes.md".to_string(),
                    PathBuf::from(format!("{base_url}/notes.md")),
                    FileType::File,
                    1,
                    None,
                    0,
                ),
            ],
        );

        let router = make_router(Some(cloud));
        let local = router.local_fs();
        let path = VirtualPath::Search {
            base: Box::new(VirtualPath::SharePoint {
                url: base_url.to_string(),
            }),
            query: Box::new(SearchQuery::new("report")),
        };
        let search_fs = router
            .resolve(&path, &local, &dummy_physical())
            .expect("a search based on the cloud should be resolvable");
        let items =
            collect_directory(search_fs.as_ref(), &PathBuf::from(path.to_canonical_url())).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    /// A search based on a cloud that is not signed in gives **the same error as when that folder
    /// is opened directly** (#652). If this turns into `SearchUnsupported`, it guides with "Search
    /// is not available in this location" instead of "Please sign in", and the user's next move
    /// changes.
    #[test]
    fn search_with_unauthenticated_cloud_base_reports_the_cloud_error() {
        use crate::domain::virtual_path::SearchQuery;

        let router = make_router(None);
        let local = router.local_fs();
        let base = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        // The error from resolving the base directly and the error via search must be of the same
        // kind.
        let direct = router
            .resolve(&base, &local, &dummy_physical())
            .err()
            .expect("it cannot be resolved when not signed in");
        assert!(matches!(direct, AppError::SharePointError(_)));

        let path = VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(SearchQuery::new("report")),
        };
        let via_search = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("search cannot be resolved either when not signed in");
        assert!(
            matches!(via_search, AppError::SharePointError(_)),
            "the authentication guidance should look the same as in navigation. got {via_search:?}"
        );
    }

    /// Content search (`content:`) on a cloud base **without server-side search** is returned as
    /// unsupported instead of silently dropping the condition (#652 / #1301).
    ///
    /// The injected `MockFileSystem` does not expose `as_searchable()`, so resolution falls to
    /// recursive traversal — a route where content matching by traversal cannot be accepted because
    /// it would download every file. Real services (Graph / Dropbox / Box) have a search API, so
    /// `content:` passes (that branch is held by the backend test of `search_filesystem`).
    #[test]
    fn search_with_cloud_base_and_content_query_is_reported_unsupported() {
        use crate::domain::virtual_path::SearchQuery;

        // Even when equivalent to authenticated (FS injected), without the capability the condition
        // itself is unsupported.
        let router = make_router(Some(Arc::new(MockFileSystem::new(vec![]))));
        let local = router.local_fs();
        let path = VirtualPath::Search {
            base: Box::new(VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team".to_string(),
            }),
            query: Box::new(SearchQuery::parse_omnibar_text("content:needle")),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("content search on a cloud base is unsupported");
        assert!(
            matches!(err, AppError::SearchUnsupported(_)),
            "unsupported should be explained with a dedicated error. got {err:?}"
        );
    }

    /// A base that cannot be traversed (a relative path etc.) is returned as unsupported. A
    /// regression of the route moved from the raw `InvalidPath` of the old implementation to
    /// [`AppError::SearchUnsupported`] with an explanation.
    #[test]
    fn search_with_unsupported_base_is_reported_unsupported() {
        use crate::domain::virtual_path::SearchQuery;

        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from(r"work\sub"))),
            query: Box::new(SearchQuery::new("report")),
        };
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("a relative path base is unsupported");
        assert!(matches!(err, AppError::SearchUnsupported(_)), "got {err:?}");
    }

    // --- S3 / S3-compatible (#407) -----------------------------------------

    /// `s3://` / `s3http://` are routed to the S3 provider.
    ///
    /// The way of judging is the same as WebDAV (a test of the implementation and a test of the
    /// wiring are different things — #708). If it reached the provider, it is
    /// [`AppError::ConnectionNotRegistered`], and if it matches nowhere, it is
    /// [`AppError::InvalidPath`].
    #[test]
    fn s3_dispatches_to_s3_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        for secure in [true, false] {
            let path = VirtualPath::S3 {
                host: "s3.example.com".to_string(),
                port: if secure { 443 } else { 80 },
                user: "AKIAEXAMPLE".to_string(),
                path: "/my-bucket".to_string(),
                secure,
            };
            let err = router
                .resolve(&path, &local, &dummy_physical())
                .err()
                .expect("an unconnected endpoint cannot be resolved");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "should have reached the S3 provider (secure={secure}). got {err:?}"
            );
        }
    }

    /// S3 is not intercepted by a provider of another scheme (a regression of the first-match
    /// order).
    #[test]
    fn s3_is_not_captured_by_local_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::S3 {
            host: "localhost".to_string(),
            port: 9000,
            user: String::new(),
            path: "/".to_string(),
            secure: false,
        };
        let result = router.resolve(&path, &local, &dummy_physical());
        assert!(
            result.is_err(),
            "the S3 path was taken by LocalSchemeProvider"
        );
    }

    // --- Seafile (#2537) -------------------------------------------------

    /// `seafile://` / `seafilehttp://` are routed to the Seafile provider.
    ///
    /// If it reached, it is [`AppError::ConnectionNotRegistered`], and if it matches nowhere, it is
    /// [`AppError::InvalidPath`]. The host is an `.invalid` that does not collide with saved
    /// connections of real data.
    #[test]
    fn seafile_dispatches_to_seafile_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        for secure in [true, false] {
            let path = VirtualPath::Seafile {
                host: "seafile-router-test.invalid".to_string(),
                port: if secure { 443 } else { 80 },
                user: "alice@example.com".to_string(),
                path: "/0f3c0000-repo-id/docs".to_string(),
                secure,
            };
            let err = router
                .resolve(&path, &local, &dummy_physical())
                .err()
                .expect("an unconnected endpoint cannot be resolved");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "should have reached the Seafile provider (secure={secure}). got {err:?}"
            );
        }
    }

    // --- MEGA (#2536) ----------------------------------------------------

    /// `mega://` is routed to the MEGA provider.
    ///
    /// If it reached, it is [`AppError::ConnectionNotRegistered`], and if it matches nowhere, it is
    /// [`AppError::InvalidPath`]. The user name is an `.invalid` that does not collide with saved
    /// connections of real data.
    #[test]
    fn mega_dispatches_to_mega_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::from_string("mega://router-test@example.invalid/AbCd1234/EfGh5678");
        assert!(path.is_mega());
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("an unconnected account cannot be resolved");
        assert!(
            matches!(err, AppError::ConnectionNotRegistered(_)),
            "should have reached the MEGA provider. got {err:?}"
        );
    }

    /// MEGA is not intercepted by a provider of another scheme (Local etc.).
    #[test]
    fn mega_is_not_captured_by_local_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Mega {
            user: "router-test@example.invalid".to_string(),
            path: "/".to_string(),
        };
        let result = router.resolve(&path, &local, &dummy_physical());
        assert!(
            result.is_err(),
            "the MEGA path was taken by LocalSchemeProvider"
        );
    }

    /// Seafile is not intercepted by a provider of another scheme (Local etc.).
    #[test]
    fn seafile_is_not_captured_by_local_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Seafile {
            host: "seafile-router-test.invalid".to_string(),
            port: 8000,
            user: String::new(),
            path: "/".to_string(),
            secure: false,
        };
        let result = router.resolve(&path, &local, &dummy_physical());
        assert!(
            result.is_err(),
            "the Seafile path was taken by LocalSchemeProvider"
        );
    }

    // --- WPD (#1401) -----------------------------------------------------

    /// `wpd://` is routed to the WPD provider, and a device that is not connected becomes
    /// [`AppError::DeviceNotConnected`]. It is neither `UnsupportedScheme` (matches nowhere) nor
    /// `ConnectionNotRegistered` (guides to the connection dialog). The name is a nonexistent
    /// `.invalid`. Device names are case-insensitive, so changing the spelling gives the same
    /// result.
    #[test]
    fn wpd_dispatches_to_wpd_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        for device in ["wpd-router-test.invalid", "WPD-Router-Test.INVALID"] {
            let path = VirtualPath::Wpd {
                device: device.to_string(),
                path: "/内部共有ストレージ/DCIM".to_string(),
            };
            let err = router
                .resolve(&path, &local, &dummy_physical())
                .err()
                .expect("a device that is not connected cannot be resolved");
            assert!(
                matches!(&err, AppError::DeviceNotConnected(name) if name == device),
                "should have reached the WPD provider ({device}). got {err:?}"
            );
        }
    }

    /// The "Devices" heading (`devices://`) is resolved as a section and is taken by neither the
    /// WPD provider nor the local one.
    #[test]
    fn devices_section_resolves_as_a_section_not_a_device() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(std::path::PathBuf::from("devices://"));
        let fs = router
            .resolve(&path, &local, &dummy_physical())
            .expect("a section heading can be resolved");
        assert!(
            !Arc::ptr_eq(&fs, &local),
            "devices:// was taken by LocalSchemeProvider"
        );
    }

    /// WebDAV is not intercepted by a provider of another scheme (a regression of the first-match
    /// order).
    #[test]
    fn webdav_is_not_captured_by_local_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::WebDav {
            host: "nas.local".to_string(),
            port: 5006,
            user: String::new(),
            path: "/".to_string(),
            secure: true,
        };
        let result = router.resolve(&path, &local, &dummy_physical());
        // If it fell to Local, it would be Ok(local_fs).
        assert!(
            result.is_err(),
            "the WebDAV path was taken by LocalSchemeProvider"
        );
    }
}
