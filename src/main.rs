use nextfiler::application::auth_service::AuthService;
use nextfiler::application::history_manager::HistoryManager;
use nextfiler::domain::archive_provider::ArchiveProvider;
use nextfiler::domain::config::ConfigStore;
use nextfiler::infrastructure;
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl;
use nextfiler::infrastructure::auth::dpapi_token_storage::{
    DpapiTokenStorage, STORAGE_KEY_ONEDRIVE_BUSINESS, STORAGE_KEY_ONEDRIVE_PERSONAL,
};
use nextfiler::infrastructure::auth::oauth_token_provider::OAuthTokenProvider;
use nextfiler::infrastructure::config_repository::ConfigRepository;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::infrastructure::zip_provider::ZipArchiveProvider;
use nextfiler::presentation::windows::main_window::MainWindow;
use std::sync::Arc;

mod logging;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    logging::init()?;
    let exe_path = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe_path.parent().unwrap_or(std::path::Path::new("."));
    let config_path = exe_dir.join("config.toml");
    let config_repo = ConfigRepository::new(config_path.to_str().unwrap_or("config.toml"));
    let config = config_repo.load();

    infrastructure::i18n::init(config.language.clone());

    let fs = Arc::new(LocalFileSystem);
    let shell_fs = Arc::new(nextfiler::infrastructure::shell_filesystem::ShellFileSystem::new());
    let history_manager = Arc::new(HistoryManager::new());

    let factory = Box::new(ArchiveFileSystemFactoryImpl);
    let zip_provider = Arc::new(ZipArchiveProvider);
    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![zip_provider];

    let config_store = Arc::new(config_repo);

    // Initialize Authentication
    let auth_config =
        nextfiler::domain::auth::AuthConfig::from_sharepoint_config(&config.sharepoint);
    let auth_service = Arc::new(AuthService::new(
        Arc::new(OAuthTokenProvider::new()),
        Arc::new(DpapiTokenStorage::new()),
        auth_config,
    ));

    // Initialize OneDrive for Business Authentication
    let odb_auth_config =
        nextfiler::domain::auth::AuthConfig::from_onedrive_business_config(&config.onedrive);
    let odb_auth_service = Arc::new(AuthService::new(
        Arc::new(OAuthTokenProvider::new()),
        Arc::new(DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS)),
        odb_auth_config,
    ));

    // Initialize OneDrive Personal Authentication
    let odp_auth_config =
        nextfiler::domain::auth::AuthConfig::from_onedrive_personal_config(&config.onedrive);
    let odp_auth_service = Arc::new(AuthService::new(
        Arc::new(OAuthTokenProvider::new()),
        Arc::new(DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL)),
        odp_auth_config,
    ));

    // Try to restore sessions
    let mut sharepoint_fs = None;
    if let Ok(true) = auth_service.try_restore_session() {
        log::info!("SharePoint authentication session restored");
        sharepoint_fs = Some(Arc::new(
            nextfiler::infrastructure::sharepoint_filesystem::SharePointFileSystem::new(
                auth_service.clone(),
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut onedrive_business_fs = None;
    if let Ok(true) = odb_auth_service.try_restore_session() {
        log::info!("OneDrive for Business authentication session restored");
        onedrive_business_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                odb_auth_service.clone(),
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Business,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut onedrive_personal_fs = None;
    if let Ok(true) = odp_auth_service.try_restore_session() {
        log::info!("OneDrive Personal authentication session restored");
        onedrive_personal_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                odp_auth_service.clone(),
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Personal,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let window = MainWindow::new(
        infrastructure::i18n::APP_NAME,
        fs,
        shell_fs,
        history_manager,
        config_store,
        factory,
        providers,
        auth_service,
        sharepoint_fs,
        odb_auth_service,
        odp_auth_service,
        onedrive_business_fs,
        onedrive_personal_fs,
    )?;
    window.run()?;

    Ok(())
}
