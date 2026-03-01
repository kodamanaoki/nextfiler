use nextfiler::application::history_manager::HistoryManager;
use nextfiler::domain::archive_provider::ArchiveProvider;
use nextfiler::domain::config::ConfigStore;
use nextfiler::infrastructure;
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl;
use nextfiler::infrastructure::config_repository::ConfigRepository;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::infrastructure::zip_provider::ZipArchiveProvider;
use nextfiler::presentation::windows::main_window::MainWindow;
use std::sync::Arc;

mod logging;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    logging::init()?;
    let exe_path = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe_path.parent().unwrap_or(std::path::Path::new("."));
    let config_path = exe_dir.join("config.toml");
    let config_repo = ConfigRepository::new(config_path.to_str().unwrap_or("config.toml"));
    let config = config_repo.load();

    infrastructure::i18n::init(config.language.clone());

    let fs = Arc::new(LocalFileSystem);
    let shell_fs = Arc::new(crate::infrastructure::shell_filesystem::ShellFileSystem::new());
    let history_manager = Arc::new(HistoryManager::new());

    let factory = Box::new(ArchiveFileSystemFactoryImpl);
    let zip_provider = Arc::new(ZipArchiveProvider);
    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![zip_provider];

    let config_store = Arc::new(config_repo);

    let window = MainWindow::new(
        infrastructure::i18n::APP_NAME,
        fs,
        shell_fs,
        history_manager,
        config_store,
        factory,
        providers,
        None, // sharepoint_fs is initially None until auth is implemented
    )?;
    window.run()?;

    Ok(())
}
