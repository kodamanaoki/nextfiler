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

/// パスの種別に応じて適切な `FileSystem` 実装を選択する。
/// スキーム→FS の解決は登録制の [`SchemeProvider`] レジストリ（#691）へ委譲する。
/// FileSystem の追加は provider 実装 1 つ + `build_scheme_providers` への登録で完結する。
pub struct FileSystemRouter {
    local_fs: Arc<dyn FileSystem>,
    /// テスト用インジェクション（`inject_*`）でスロットへ直接投入するために保持する。
    #[cfg(test)]
    cloud_fs: Arc<CloudFileSystems>,
    /// スキーム解決プロバイダー（先頭一致で評価）。
    providers: Vec<Arc<dyn SchemeProvider>>,
    /// ロケーションごとの解決口（#2138）。`location_resolver()` で取り出せる。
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

    /// ロケーションごとの解決口（#652 / #1318 / #2138）。`Send + Sync` なので背景スレッドへ
    /// 持ち出せる。現在地の文脈は持たない（[`resolve_initial`](Self::resolve_initial) と同じ）。
    pub fn location_resolver(&self) -> Arc<dyn LocationFileSystemResolver> {
        self.location_resolver.clone()
    }

    /// パスに対応する `FileSystem` 実装を返す。
    /// 登録された [`SchemeProvider`] を **先頭一致**で評価する。アーカイブ FS の再利用判定の
    /// ために `current_fs` と `current_path` を [`ResolveContext`] として渡す。
    pub fn resolve(
        &self,
        path: &VirtualPath,
        current_fs: &Arc<dyn FileSystem>,
        current_path: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_in(path, Some((current_fs, current_path)))
    }

    /// **現在地がまだ無い時点**（`Navigator` の生成）の解決（#1199）。
    ///
    /// [`resolve`](Self::resolve) へ「解決対象そのもの」を現在地として渡してはいけない。
    /// アーカイブは「現在地が同じアーカイブなら FS を作り直さない」再利用条件を持つため、
    /// パスだけが一致して条件が成立し、まだそのアーカイブの FS ではない現在の FS
    /// （生成時点は `local_fs`）がそのまま返る。結果、アーカイブを開始パスにしたタブは
    /// ローカル FS でアーカイブ内を見に行き、必ず「アーカイブ内にパスが存在しません」になる。
    pub fn resolve_initial(&self, path: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_in(path, None)
    }

    /// `path` が指す項目が**実体としてアーカイブファイル**か（#1199）。
    ///
    /// argv / IPC のパスを [`VirtualPath::from_physical_resolving_archives`] で分解するとき、
    /// 「この成分の先へアーカイブとして入ってよいか」を実体で確かめるために渡す述語。判定は
    /// パスのスキームを持つ [`SchemeProvider`] へ委譲する（物理は `local_fs`、アーカイブ内は
    /// 親アーカイブのエントリ種別）。
    pub fn is_archive_file(&self, path: &VirtualPath) -> bool {
        self.providers
            .iter()
            .find(|provider| provider.supports(path))
            .is_some_and(|provider| provider.is_archive_file(path))
    }

    /// [`resolve`](Self::resolve) / [`resolve_initial`](Self::resolve_initial) の共通本体。
    fn resolve_in(
        &self,
        path: &VirtualPath,
        current: Option<(&Arc<dyn FileSystem>, &VirtualPath)>,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // **未解決の埋め草は「現在地の FS」として渡さない**（#1802）。再利用条件を持つ
        // provider（アーカイブ）は、現在地が同じアーカイブなら `ctx.current` の FS をそのまま
        // 返す。埋め草がそこに座っていると**実 FS の代わりに埋め草が返り**、以後どう操作しても
        // 開けない——鍵の要る書庫を復元したタブで正しいパスワードを入れても、再試行の
        // `resolve` が埋め草を返して `exists()` が偽になり `PathNotFound` で終わる
        // （PR#1807 レビュー P2）。
        //
        // 判定はここ 1 か所に置く。`prepare_set_path` / `prepare_go_back` /
        // `prepare_go_forward` / `set_path` / `resolve_fs` が全てここへ集まるので、入口ごとに
        // 手当てすると増えたときに漏れる（#1672 と同型）。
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

    // ─── テスト用インジェクション ────────────────────────────────────────────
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

    /// コントロールパネル（カテゴリ表示）の解析名。**実在する CLSID を使う**（#1572）。
    ///
    /// ここは `MockFileSystem` なので文字列は何でもテストが通ってしまうが、シェルの解析名を
    /// 書くなら実在するものにする。以前は `::{26EE0668-A00A-4427-8811-D5CFC39C9E7F}` という
    /// 存在しない CLSID が置かれていて、#1564 の実機調査がこの値をそのままシェルへ投げた結果
    /// 「コントロールパネルが列挙できない」という誤った不具合（#1572）が起票された。実際に
    /// 失敗していたのは `SHCreateItemFromParsingName`（`E_INVALIDARG`）で、本物の CLSID なら
    /// 9 件を普通に列挙できる。
    const CONTROL_PANEL: &str = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";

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

    /// 生成されるアーカイブ FS として決め打ちの FS を返すファクトリ。アーカイブ内エントリの
    /// 種別（`get_item`）を組み立てたいテスト用。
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

    // ─── 未対応スキーム（#1302）─────────────────────────────────────────────

    /// 既知のどのスキームにも一致しない `scheme://` は、ローカル FS へ落ちる前に止まる。
    ///
    /// 落ちてしまうと Win32 のファイル名規則（`:` は禁止文字）で弾かれ、**入力が URL
    /// だったことに触れない**「無効なファイル名です」になる。`Ok(local_fs)` になっていないこと
    /// ではなく、**この型のエラーであること**を見るのが要点で、前者だけだと後段の別の失敗と
    /// 区別が付かない。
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
                .unwrap_or_else(|| panic!("{input} は解決できてはいけない"));
            assert!(
                matches!(&err, AppError::UnsupportedScheme(s) if s == scheme),
                "{input} は未対応スキームとして説明されるべき。got {err:?}"
            );
        }
    }

    /// 対応クラウドのどれでもない `https://` は、スキームではなく **URL** として説明する。
    /// https 自体は SharePoint / OneDrive / Dropbox が使うので、「このスキームには対応して
    /// いません: https://」は事実に反する。
    #[test]
    fn unrecognized_https_url_is_reported_as_an_unsupported_url() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("https://example.com/docs"));
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("未対応 URL は解決できない");
        assert!(
            matches!(&err, AppError::UnsupportedUrl(u) if u == "https://example.com/docs"),
            "got {err:?}"
        );
    }

    /// ローカルの各パス形は巻き込まれない（#1302）。ドライブレター・UNC・ネイティブ表記の
    /// アーカイブ内パスは、今までどおりローカル FS へ振り分けられる。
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
                .unwrap_or_else(|e| panic!("{input} はローカル FS へ振り分けられるべき: {e:?}"));
            assert!(Arc::ptr_eq(&result, &local), "input={input}");
        }
    }

    /// サーバーだけの `\\h`（#1489）はローカル FS でなく共有一覧 FS へ解決され、
    /// `\\h\s` 以下は今までどおりローカル FS のまま。
    #[test]
    fn router_routes_bare_server_to_server_fs() {
        use crate::domain::file_system::collect_directory;
        let router = make_router(None);
        let local = router.local_fs();

        for input in [r"\\h", r"\\h\", "//h"] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let fs = router
                .resolve(&path, &local, &dummy_physical())
                .unwrap_or_else(|e| panic!("{input} は解決できるべき: {e:?}"));
            assert!(!Arc::ptr_eq(&fs, &local), "{input} がローカル FS に落ちた");
            // 共有一覧 FS は自ルート外（`\\h\s`）を弾く。ローカルの Mock は通す。
            assert!(
                collect_directory(fs.as_ref(), Path::new(r"\\h\s")).is_err(),
                "{input}: 解決先が共有一覧 FS ではない"
            );
        }

        for input in [r"\\h\s", r"\\h\s\sub"] {
            let path = VirtualPath::Physical(PathBuf::from(input));
            let fs = router.resolve(&path, &local, &dummy_physical()).unwrap();
            assert!(Arc::ptr_eq(&fs, &local), "{input} はローカル FS のまま");
        }
    }

    /// **登録済みの全スキームが未対応判定に巻き込まれないこと**（#1302）。
    ///
    /// 未対応判定は「疑似ルートを全部通り過ぎた `scheme://`」という**順序**で成立している。
    /// 既知スキームの一覧を持たない代わりに、順序が崩れたり新しい疑似ルートが
    /// `UnsupportedSchemeProvider` より後ろへ挿されたりすると、対応しているのに未対応と
    /// 言い出す。対象を統合レジストリ（[`scheme_descriptors`]）から生成しているので、
    /// スキームが増えてもこのテストは自動で追随する。
    ///
    /// 未ログインのクラウドはここでは解決に失敗するが、それは別種のエラー（`SharePointError`
    /// 等）なので、見るのは**未対応スキーム／URL でないこと**に限る。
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
        assert!(!targets.is_empty(), "スキームが 1 つも登録されていない");
        // サイトノードはルートではなく接頭辞なので、レジストリからは生成できない。
        let site = format!("{SHAREPOINT_SITE_PREFIX}https://contoso.sharepoint.com/sites/Team");
        targets.push((site.clone(), VirtualPath::Physical(PathBuf::from(&site))));

        for (label, vpath) in targets {
            if let Err(err) = router.resolve(&vpath, &local, &dummy_physical()) {
                assert!(
                    !matches!(
                        err,
                        AppError::UnsupportedScheme(_) | AppError::UnsupportedUrl(_)
                    ),
                    "{label} は対応済みのスキームなのに未対応として弾かれた: {err:?}"
                );
            }
        }
    }

    // ─── セクション疑似ルート（#656） ─────────────────────────────────────

    #[test]
    fn drives_root_returns_pseudo_fs_listing_local_drives() {
        use crate::domain::file_system::collect_directory;
        let router = make_router(None);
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
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from("cloud://"));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        assert!(!Arc::ptr_eq(&result, &local));
        // ConfigStore 未投入＝既定設定（全サービス無効、#639）は空リスティング。
        let items = collect_directory(result.as_ref(), Path::new("cloud://")).unwrap();
        assert!(items.is_empty());
    }

    // ─── クラウド疑似ルート（#608 / #609） ────────────────────────────────
    // これらは `Physical` の特殊文字列で、キャッチオールの Local より前に評価される
    // （レジストリの先頭一致）。Local へフォールバックせず専用の疑似 FS が返ることを確認する。

    #[test]
    fn onedrive_root_returns_pseudo_fs_not_local() {
        use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
        // Local フォールバックではなく OneDrive ルート疑似 FS が返る。
        assert!(!Arc::ptr_eq(&result, &local));
    }

    #[test]
    fn sharepoint_root_returns_pseudo_fs_not_local() {
        use crate::infrastructure::sharepoint_root_filesystem::{
            SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
        };
        let router = make_router(None);
        let local = router.local_fs();
        // トップノードとサイトノード（`sharepoint-site://{url}`）の両方を確認する。
        for p in [
            SHAREPOINT_ROOT_PATH.to_string(),
            format!("{SHAREPOINT_SITE_PREFIX}https://contoso.sharepoint.com/sites/Team"),
        ] {
            let path = VirtualPath::Physical(PathBuf::from(&p));
            let result = router.resolve(&path, &local, &dummy_physical()).unwrap();
            assert!(
                !Arc::ptr_eq(&result, &local),
                "{p} は疑似 FS に解決されるべき"
            );
        }
    }

    // ─── Shell ────────────────────────────────────────────────────────────

    #[test]
    fn shell_existing_returns_shell_fs() {
        // ローカルにArcを保持してptr_eqで実体同一性を確認する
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
        // TrackingFactory で factory.create() が実際に1回呼ばれることを検証する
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
        // current_fs として archive_fs を渡す → 同じアーカイブなので再利用される
        let result = router
            .resolve(&target_path, &archive_fs, &current_path)
            .unwrap();
        assert!(Arc::ptr_eq(&result, &archive_fs));
    }

    /// **未解決の埋め草は再利用されない**（#1802 / PR#1807 レビュー P2）。
    ///
    /// 鍵の要る書庫を開いていたタブは、`resolve` が `ArchivePasswordRequired` を返すため
    /// [`UnresolvedFileSystem`] を掴んだまま復元される。そのまま現在地の FS として渡すと、
    /// 同じ書庫を指す再利用条件が成立して**埋め草が実 FS の代わりに返る**。埋め草の
    /// `exists()` は常に偽なので、その後は `PathNotFound` になり——**正しいパスワードを
    /// 入れても開き直せない**。鍵を尋ねた後の再試行はこの `resolve` を通るので、ここで
    /// 塞がないと #1397 のプロンプトが無意味になる。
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
        // 「鍵が要って開けなかった」まま現在地に座っている埋め草。
        let placeholder: Arc<dyn FileSystem> = Arc::new(UnresolvedFileSystem::new(
            AppError::ArchivePasswordRequired("archive.zip".to_string()),
        ));

        let result = router
            .resolve(&inside, &placeholder, &inside)
            .expect("鍵が預けられた後は開けるべき");

        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "埋め草を再利用してしまい、書庫を開き直していない"
        );
        assert!(
            !Arc::ptr_eq(&result, &placeholder),
            "埋め草がそのまま返っている（以後どう操作しても開けない）"
        );
        assert!(
            result.unresolved_cause().is_none(),
            "返ってきたのが実 FS ではなく未解決のまま"
        );
    }

    /// **現在地が無い解決（生成時点）は、パスが同じでも FS を作る**（#1199）。
    ///
    /// `resolve()` に「解決対象そのもの」を現在地として渡すと、パスだけを見る再利用条件が
    /// 成立し、まだそのアーカイブの FS ではない現在の FS（生成時点は `local_fs`）が
    /// 返ってしまう。`resolve_initial()` はその取り違えを構造的に防ぐ。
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

        let result = router.resolve_initial(&path).expect("解決できるべき");

        assert_eq!(
            *create_count.lock().unwrap(),
            1,
            "現在地が無いのだからアーカイブ FS を作るべき"
        );
        assert!(
            !Arc::ptr_eq(&result, &local_fs),
            "local_fs を使い回してはいけない（アーカイブ内をローカル FS で見に行くことになる）"
        );
    }

    /// **アーカイブ内の「アーカイブ拡張子を持つディレクトリ」はアーカイブファイルではない**
    /// （PR#1205 レビュー指摘）。ZIP の中に `assets.zip/` というディレクトリは作れる。ここを
    /// 拡張子だけで真にすると、argv の分解が実在しないネストアーカイブを組み立て、
    /// **一覧では開けるパスが argv からだけ開けなくなる**。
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
            "外側アーカイブ内のディレクトリをネストアーカイブとみなしてはいけない"
        );
        assert!(
            router.is_archive_file(&VirtualPath::Archive {
                archive_path: outer,
                internal_path: PathBuf::from("inner.zip"),
            }),
            "同名でもディレクトリでなければネストアーカイブとして入れる"
        );
    }

    /// 物理側は「実在してアーカイブ拡張子を持つ**ファイル**」だけが真。`foo.zip` という名前の
    /// ディレクトリも、存在しないパスも false（#1199）。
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
        assert!(probe("C:\\work\\src.zip"), "実在するアーカイブファイル");
        assert!(
            !probe("C:\\work\\bundle.zip"),
            "アーカイブ拡張子でもディレクトリなら false"
        );
        assert!(!probe("C:\\work\\notes.txt"), "アーカイブ拡張子でない");
    }

    #[test]
    fn archive_no_provider_returns_error() {
        let router = make_router(None);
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
        auth_services.insert(ServiceType::SharePoint, make_auth_service(false)); // 未ログイン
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
            "共有ホルダー経由なら同一アカウントは別ルーターでも同一インスタンスに解決されるべき"
        );
        assert!(Arc::ptr_eq(&a, &mock_gd));
    }

    // ─── WebDAV（#870）──────────────────────────────────────────────────

    /// `davs://` / `webdav://` が WebDAV プロバイダーへ振り分けられること。
    ///
    /// 未接続エンドポイントの解決は失敗するが、その失敗の種類で判定できる:
    /// プロバイダーに届いていれば [`AppError::ConnectionNotRegistered`]（＝接続ダイアログへ
    /// 誘導すべき状態）、どのプロバイダーにも一致しなければ [`AppError::InvalidPath`] になる。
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
                .expect("未接続エンドポイントは解決できない");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "WebDAV プロバイダーへ到達しているべき（secure={secure}）。got {err:?}"
            );
        }
    }

    // ─── 検索（search://）の基底解決（#652）──────────────────────────────

    /// クラウドフォルダーを基底にした `search://` が、そのサービスの FS で走査されること。
    ///
    /// 検索バックエンドは基底 FS を**このレジストリへ戻って**解決する。配線が切れていると
    /// 「この場所では検索できません」に落ちるので、結果が返ることまで見る。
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
            .expect("クラウド基底の検索が解決できるべき");
        let items =
            collect_directory(search_fs.as_ref(), &PathBuf::from(path.to_canonical_url())).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    /// 未ログインのクラウドを基底にした検索は、**そのフォルダーを直接開いたときと同じエラー**に
    /// なる（#652）。ここが `SearchUnsupported` に化けると、「ログインしてください」ではなく
    /// 「この場所では検索できません」と案内してしまい、利用者の次の一手が変わる。
    #[test]
    fn search_with_unauthenticated_cloud_base_reports_the_cloud_error() {
        use crate::domain::virtual_path::SearchQuery;

        let router = make_router(None);
        let local = router.local_fs();
        let base = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        // 基底を直接解決したときのエラーと、検索経由のエラーが同種であること。
        let direct = router
            .resolve(&base, &local, &dummy_physical())
            .err()
            .expect("未ログインでは解決できない");
        assert!(matches!(direct, AppError::SharePointError(_)));

        let path = VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(SearchQuery::new("report")),
        };
        let via_search = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("未ログインでは検索も解決できない");
        assert!(
            matches!(via_search, AppError::SharePointError(_)),
            "認証誘導はナビゲーションと同じ見え方にすべき。got {via_search:?}"
        );
    }

    /// **サーバーサイド検索を持たない**クラウド基底での内容検索（`content:`）は、条件を黙って
    /// 落とさずに非対応として返る（#652 / #1301）。
    ///
    /// 投入する `MockFileSystem` は `as_searchable()` を公開しないので、解決は再帰走査へ落ちる
    /// ——走査での内容照合は全ファイルのダウンロードになるため引き受けられない、という経路。
    /// 実サービス（Graph / Dropbox / Box）は検索 API を持つので `content:` は通る（その分岐は
    /// `search_filesystem` のバックエンドテストが持つ）。
    #[test]
    fn search_with_cloud_base_and_content_query_is_reported_unsupported() {
        use crate::domain::virtual_path::SearchQuery;

        // 認証済み相当（FS 投入済み）でも、能力が無ければ条件そのものが非対応。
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
            .expect("クラウド基底の内容検索は非対応");
        assert!(
            matches!(err, AppError::SearchUnsupported(_)),
            "非対応は専用エラーで説明すべき。got {err:?}"
        );
    }

    /// 走査できない基底（相対パス等）は非対応として返る。旧実装の生の `InvalidPath` から
    /// 説明付きの [`AppError::SearchUnsupported`] へ移した経路の回帰。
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
            .expect("相対パス基底は非対応");
        assert!(matches!(err, AppError::SearchUnsupported(_)), "got {err:?}");
    }

    // ─── S3 / S3 互換（#407）────────────────────────────────────────────

    /// `s3://` / `s3http://` が S3 プロバイダーへ振り分けられること。
    ///
    /// 判定の仕方は WebDAV と同じ（実装と配線のテストは別物 — #708）。プロバイダーへ
    /// 届いていれば [`AppError::ConnectionNotRegistered`]、どこにも一致しなければ
    /// [`AppError::InvalidPath`] になる。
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
                .expect("未接続エンドポイントは解決できない");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "S3 プロバイダーへ到達しているべき（secure={secure}）。got {err:?}"
            );
        }
    }

    /// S3 は他スキームのプロバイダーに横取りされないこと（先頭一致の順序回帰）。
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
            "S3 パスが LocalSchemeProvider に取られている"
        );
    }

    // ─── Seafile（#2537）────────────────────────────────────────────────

    /// `seafile://` / `seafilehttp://` が Seafile プロバイダーへ振り分けられること。
    ///
    /// 届いていれば [`AppError::ConnectionNotRegistered`]、どこにも一致しなければ
    /// [`AppError::InvalidPath`] になる。ホストは実データの保存接続と衝突しない `.invalid`。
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
                .expect("未接続エンドポイントは解決できない");
            assert!(
                matches!(err, AppError::ConnectionNotRegistered(_)),
                "Seafile プロバイダーへ到達しているべき（secure={secure}）。got {err:?}"
            );
        }
    }

    // ─── MEGA（#2536）───────────────────────────────────────────────────

    /// `mega://` が MEGA プロバイダーへ振り分けられること。
    ///
    /// 届いていれば [`AppError::ConnectionNotRegistered`]、どこにも一致しなければ
    /// [`AppError::InvalidPath`] になる。ログイン名は実データの保存接続と衝突しない `.invalid`。
    #[test]
    fn mega_dispatches_to_mega_provider() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::from_string("mega://router-test@example.invalid/AbCd1234/EfGh5678");
        assert!(path.is_mega());
        let err = router
            .resolve(&path, &local, &dummy_physical())
            .err()
            .expect("未接続のアカウントは解決できない");
        assert!(
            matches!(err, AppError::ConnectionNotRegistered(_)),
            "MEGA プロバイダーへ到達しているべき。got {err:?}"
        );
    }

    /// MEGA は他スキームのプロバイダー（Local など）に横取りされないこと。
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
            "MEGA パスが LocalSchemeProvider に取られている"
        );
    }

    /// Seafile は他スキームのプロバイダー（Local など）に横取りされないこと。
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
            "Seafile パスが LocalSchemeProvider に取られている"
        );
    }

    // ─── WPD（#1401）────────────────────────────────────────────────────

    /// `wpd://` が WPD プロバイダーへ振り分けられ、つながっていないデバイスは
    /// [`AppError::DeviceNotConnected`] になること。`UnsupportedScheme`（どこにも一致しない）や
    /// `ConnectionNotRegistered`（接続ダイアログへ誘導される）ではない。名前は実在しない
    /// `.invalid`。デバイス名の大文字小文字は区別されないので、綴りを変えても同じ。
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
                .expect("つながっていないデバイスは解決できない");
            assert!(
                matches!(&err, AppError::DeviceNotConnected(name) if name == device),
                "WPD プロバイダーへ到達しているべき（{device}）。got {err:?}"
            );
        }
    }

    /// 「デバイス」見出し（`devices://`）はセクションとして解決され、WPD プロバイダーにも
    /// ローカルにも取られないこと。
    #[test]
    fn devices_section_resolves_as_a_section_not_a_device() {
        let router = make_router(None);
        let local = router.local_fs();
        let path = VirtualPath::Physical(std::path::PathBuf::from("devices://"));
        let fs = router
            .resolve(&path, &local, &dummy_physical())
            .expect("セクション見出しは解決できる");
        assert!(
            !Arc::ptr_eq(&fs, &local),
            "devices:// が LocalSchemeProvider に取られている"
        );
    }

    /// WebDAV は他スキームのプロバイダーに横取りされないこと（先頭一致の順序回帰）。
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
        // Local へ落ちていれば Ok(local_fs) になってしまう。
        assert!(
            result.is_err(),
            "WebDAV パスが LocalSchemeProvider に取られている"
        );
    }
}
