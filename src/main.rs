use nextfiler::application::history_manager::HistoryManager;
use nextfiler::domain::archive_provider::ArchiveProvider;
use nextfiler::infrastructure;
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl;
use nextfiler::infrastructure::config_repository::ConfigRepository;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::infrastructure::zip_provider::ZipArchiveProvider;
use nextfiler::presentation::windows::main_window::MainWindow;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,i18n_embed=warn"),
    )
    .init();
    let exe_path = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe_path.parent().unwrap_or(std::path::Path::new("."));
    let config_path = exe_dir.join("config.toml");
    let config_repo = ConfigRepository::new(config_path.to_str().unwrap_or("config.toml"));
    let config = config_repo.load();

    infrastructure::i18n::init(config.language.clone());

    let fs = Arc::new(LocalFileSystem);
    let history_manager = Arc::new(HistoryManager::new());

    let factory = Box::new(ArchiveFileSystemFactoryImpl);
    let zip_provider = Arc::new(ZipArchiveProvider);
    let providers: Vec<Arc<dyn ArchiveProvider>> = vec![zip_provider];

    // MainWindow::new internally calls WindowState::new.
    // Wait, MainWindow::new calls WindowState::new. I need to check MainWindow::new signature.
    // I should update MainWindow::new as well.
    let window = MainWindow::new(
        "NextFiler",
        fs,
        history_manager,
        config_repo,
        factory,
        providers,
    )?;
    window.run()?;

    Ok(())
}
