use nextfiler::application::auth_service::AuthService;
use nextfiler::application::auth_services::AuthServices;
use nextfiler::application::history_manager::HistoryManager;
use nextfiler::application::registered_folder_manager::RegisteredFolderManager;
use nextfiler::domain::archive_provider::ArchiveProvider;
use nextfiler::domain::auth::ServiceType;
use nextfiler::domain::config::ConfigStore;
use nextfiler::infrastructure;
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl;
use nextfiler::infrastructure::auth::dpapi_token_storage::{
    DpapiTokenStorage, STORAGE_KEY_BOX, STORAGE_KEY_DROPBOX, STORAGE_KEY_GOOGLE_DRIVE,
    STORAGE_KEY_MICROSOFT_BUSINESS, STORAGE_KEY_ONEDRIVE_PERSONAL,
};
use nextfiler::infrastructure::auth::oauth_token_provider::OAuthTokenProvider;
use nextfiler::infrastructure::cab_provider::CabArchiveProvider;
use nextfiler::infrastructure::config_repository::ConfigRepository;
use nextfiler::infrastructure::gz_provider::GzArchiveProvider;
use nextfiler::infrastructure::iso_provider::IsoArchiveProvider;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::infrastructure::lz4_provider::Lz4ArchiveProvider;
use nextfiler::infrastructure::lzh_provider::LzhArchiveProvider;
use nextfiler::infrastructure::rar_provider::RarArchiveProvider;
use nextfiler::infrastructure::sevenz_provider::SevenZArchiveProvider;
use nextfiler::infrastructure::tar_provider::TarArchiveProvider;
use nextfiler::infrastructure::xz_provider::XzArchiveProvider;
use nextfiler::infrastructure::zip_provider::ZipArchiveProvider;
use nextfiler::infrastructure::zst_provider::ZstArchiveProvider;
use nextfiler::presentation::windows::main_window::MainWindow;
use std::sync::Arc;

mod logging;

/// `OAuthTokenProvider` + `DpapiTokenStorage` + `AuthConfig` の 3 点セットで
/// `AuthService` を構築する。5 系統のクラウド認証で共通の生成手順を 1 箇所に集約する
/// （`AuthConfig` の組み立てと GD/Box の secret 移行は各サービス固有なので呼び出し側に残す）。
fn make_auth_service(
    storage_key: &str,
    config: nextfiler::domain::auth::AuthConfig,
) -> Arc<AuthService> {
    Arc::new(AuthService::new(
        Arc::new(OAuthTokenProvider::new()),
        Arc::new(DpapiTokenStorage::with_key(storage_key)),
        config,
    ))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    logging::init()?;

    // reqwest を rustls-no-provider 構成にしているため、TLS 用の暗号 provider (ring) を
    // プロセス既定として起動時に登録しておく (登録前に Client を生成すると panic する)。
    infrastructure::http_client::ensure_crypto_provider();

    let exe_path = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe_path.parent().unwrap_or(std::path::Path::new("."));
    let config_path = exe_dir.join("config.toml");
    let config_repo = ConfigRepository::new(config_path.to_str().unwrap_or("config.toml"));
    let mut config = config_repo.load();

    // ZIP ファイル名復号用のコードページ初期値を確定する。
    // 初回起動時はシステムの ANSI コードページ (`GetACP()`) を取得し、設定として保存する。
    // 以後は保存済みの値を使うため、閲覧者の OS ロケールに暗黙依存しない。
    if config.zip_filename_encoding.is_none() {
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        config.zip_filename_encoding = Some(acp);
        if let Err(e) = config_repo.save(&config) {
            log::warn!(
                "Failed to persist initial zip_filename_encoding ({}) to config: {:?}",
                acp,
                e
            );
        }
    }

    infrastructure::i18n::init(config.language.clone())?;

    // ダークモード対応: uxtheme.dll の非公開 API でアプリ全体のモードを設定する
    // (Win10 1903+ / Win11。APIが存在しない環境では何もしない)
    {
        use nextfiler::presentation::dark_mode::{self, app_mode};
        use nextfiler::presentation::theme::ThemeMode;
        let mode_str = config
            .theme
            .as_ref()
            .map(|t| t.mode.as_str())
            .unwrap_or("system");
        let preferred = match ThemeMode::from(mode_str) {
            ThemeMode::Dark => app_mode::FORCE_DARK,
            ThemeMode::Light => app_mode::FORCE_LIGHT,
            ThemeMode::System => app_mode::ALLOW_DARK,
        };
        dark_mode::set_preferred_app_mode(preferred);
    }

    let fs = Arc::new(LocalFileSystem);
    let shell_fs = Arc::new(nextfiler::infrastructure::shell_filesystem::ShellFileSystem::new());
    let history_manager = Arc::new(HistoryManager::new());
    let registered_folder_manager = Arc::new(RegisteredFolderManager::new());

    let factory = Box::new(ArchiveFileSystemFactoryImpl);
    // 初回起動時の初期化で常に `Some(_)` になるが、保険として UTF-8 (65001) にフォールバック。
    let zip_code_page = config.zip_filename_encoding.unwrap_or(65001);
    let zip_provider = Arc::new(ZipArchiveProvider::new(zip_code_page));
    let sevenz_provider = Arc::new(SevenZArchiveProvider);
    let tar_provider = Arc::new(TarArchiveProvider);
    let rar_provider = Arc::new(RarArchiveProvider);
    let gz_provider = Arc::new(GzArchiveProvider);
    let xz_provider = Arc::new(XzArchiveProvider);
    let zst_provider = Arc::new(ZstArchiveProvider);
    let lz4_provider = Arc::new(Lz4ArchiveProvider);
    let cab_provider = Arc::new(CabArchiveProvider);
    let iso_provider = Arc::new(IsoArchiveProvider);
    let lzh_provider = Arc::new(LzhArchiveProvider);
    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
        zip_provider,
        sevenz_provider,
        tar_provider,
        rar_provider,
        gz_provider,
        xz_provider,
        zst_provider,
        lz4_provider,
        cab_provider,
        iso_provider,
        lzh_provider,
    ];

    let config_store = Arc::new(config_repo);

    // Initialize Microsoft Business Authentication (SharePoint + OneDrive for Business 共通)
    // 両サービスは同一の Azure AD テナントで認証できるため、単一の AuthService を共有する
    let ms_business_config =
        nextfiler::domain::auth::AuthConfig::from_microsoft_business_config(&config.sharepoint);
    let ms_business_auth_service =
        make_auth_service(STORAGE_KEY_MICROSOFT_BUSINESS, ms_business_config);

    // Initialize OneDrive Personal Authentication (MSA は別テナント・別スコープのため独立)
    let odp_auth_config =
        nextfiler::domain::auth::AuthConfig::from_onedrive_personal_config(&config.onedrive);
    let odp_auth_service = make_auth_service(STORAGE_KEY_ONEDRIVE_PERSONAL, odp_auth_config);

    // Initialize Google Drive Authentication (Bring-your-own credentials)
    // client_id は config.toml、client_secret は DPAPI ストアから解決する。
    // 旧 config.toml に平文 secret が残っていれば DPAPI へ移行し、toml から除去する。
    let gd_client_id = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let gd_legacy_secret = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let (gd_client_secret, gd_secret_migrated) =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_google_drive_secret(
            gd_legacy_secret.as_deref(),
        );
    if gd_secret_migrated {
        // skip_serializing により再保存で平文 secret が toml から取り除かれる
        if let Some(gd) = config.google_drive.as_mut() {
            gd.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Google Drive client_secret migration: {e:?}");
        } else {
            log::info!("Migrated Google Drive client_secret from config.toml to DPAPI store");
        }
    }
    let gd_auth_config =
        nextfiler::domain::auth::AuthConfig::for_google_drive(gd_client_id, gd_client_secret);
    let gd_auth_service = make_auth_service(STORAGE_KEY_GOOGLE_DRIVE, gd_auth_config);

    // Initialize Dropbox Authentication
    let db_auth_config = nextfiler::domain::auth::AuthConfig::from_dropbox_config(&config.dropbox);
    let db_auth_service = make_auth_service(STORAGE_KEY_DROPBOX, db_auth_config);

    // Initialize Box Authentication (Bring-your-own credentials)
    // Google Drive と同じく client_id は config.toml、client_secret は DPAPI ストアから
    // 解決する。旧 config.toml に平文 secret が残っていれば DPAPI へ移行し toml から除去する。
    let box_client_id = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let box_legacy_secret = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let (box_client_secret, box_secret_migrated) =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_box_secret(
            box_legacy_secret.as_deref(),
        );
    if box_secret_migrated {
        // skip_serializing により再保存で平文 secret が toml から取り除かれる
        if let Some(b) = config.box_storage.as_mut() {
            b.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Box client_secret migration: {e:?}");
        } else {
            log::info!("Migrated Box client_secret from config.toml to DPAPI store");
        }
    }
    let box_auth_config =
        nextfiler::domain::auth::AuthConfig::for_box(box_client_id, box_client_secret);
    let box_auth_service = make_auth_service(STORAGE_KEY_BOX, box_auth_config);

    // 全サービスの AuthService を ServiceType レジストリへ束ねる。以降、各層のコンストラクタは
    // このレジストリ 1 つを共有する（旧: 6 個の AuthService 引数を全層でバケツリレー）。
    // SharePoint と OneDrive for Business は同一インスタンスを 2 キーで共有登録する。
    let mut auth_services = AuthServices::new();
    auth_services.insert(ServiceType::SharePoint, ms_business_auth_service.clone());
    auth_services.insert(ServiceType::OneDriveBusiness, ms_business_auth_service);
    auth_services.insert(ServiceType::OneDrivePersonal, odp_auth_service);
    auth_services.insert(ServiceType::GoogleDrive, gd_auth_service);
    auth_services.insert(ServiceType::Dropbox, db_auth_service);
    auth_services.insert(ServiceType::Box, box_auth_service);
    let auth_services = Arc::new(auth_services);

    // Try to restore sessions
    // 各サービスの AuthService はレジストリから ServiceType で引く。
    // Microsoft Business 認証が復元できた場合は SharePoint と OneDrive Business の両方を有効化
    // する（1 認証インスタンスから 2 つの FS を生成する非対称性のため、ここはループ化しない）。
    let mut sharepoint_fs = None;
    let mut onedrive_business_fs = None;
    if let Some(ms_business_auth) = auth_services.get(ServiceType::SharePoint)
        && let Ok(true) = ms_business_auth.try_restore_session()
    {
        log::info!(
            "Microsoft Business (SharePoint + OneDrive for Business) authentication session restored"
        );
        sharepoint_fs = Some(Arc::new(
            nextfiler::infrastructure::sharepoint_filesystem::SharePointFileSystem::new(
                ms_business_auth.clone(),
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
        onedrive_business_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                ms_business_auth,
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Business,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut onedrive_personal_fs = None;
    if let Some(odp_auth) = auth_services.get(ServiceType::OneDrivePersonal)
        && let Ok(true) = odp_auth.try_restore_session()
    {
        log::info!("OneDrive Personal authentication session restored");
        onedrive_personal_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                odp_auth,
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Personal,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut google_drive_fs = None;
    if let Some(gd_auth) = auth_services.get(ServiceType::GoogleDrive)
        && let Ok(true) = gd_auth.try_restore_session()
    {
        log::info!("Google Drive authentication session restored");
        google_drive_fs = Some(Arc::new(
            nextfiler::infrastructure::google_drive_filesystem::GoogleDriveFileSystem::new(gd_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut dropbox_fs = None;
    if let Some(db_auth) = auth_services.get(ServiceType::Dropbox)
        && let Ok(true) = db_auth.try_restore_session()
    {
        log::info!("Dropbox authentication session restored");
        dropbox_fs = Some(Arc::new(
            nextfiler::infrastructure::dropbox_filesystem::DropboxFileSystem::new(db_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut box_fs = None;
    if let Some(box_auth) = auth_services.get(ServiceType::Box)
        && let Ok(true) = box_auth.try_restore_session()
    {
        log::info!("Box authentication session restored");
        box_fs = Some(Arc::new(
            nextfiler::infrastructure::box_filesystem::BoxFileSystem::new(box_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut window = MainWindow::new(
        infrastructure::i18n::APP_NAME,
        fs,
        shell_fs,
        history_manager,
        registered_folder_manager,
        config_store,
        factory,
        providers,
        auth_services,
        sharepoint_fs,
        onedrive_business_fs,
        onedrive_personal_fs,
        google_drive_fs,
        dropbox_fs,
        box_fs,
    )?;
    window.run()?;

    Ok(())
}
