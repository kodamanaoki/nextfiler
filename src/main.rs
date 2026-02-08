#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_else_if)]
#![allow(clippy::collapsible_match)]
#![allow(dead_code)]

mod application;
mod domain;
mod infrastructure;
mod presentation;

#[cfg(test)]
pub mod test_mocks;

use crate::presentation::windows::main_window::MainWindow;
use infrastructure::config_repository::ConfigRepository;

use application::history_manager::HistoryManager;
use infrastructure::local_filesystem::LocalFileSystem;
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

    let factory = Box::new(crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl);
    let zip_provider = Arc::new(crate::infrastructure::zip_provider::ZipArchiveProvider);
    let providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>> =
        vec![zip_provider];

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
    log::info!("Application exited main loop gracefully.");

    Ok(())
}
