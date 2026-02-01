#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_else_if)]
#![allow(clippy::collapsible_match)]
#![allow(dead_code)]

mod application;
mod domain;
mod infrastructure;
mod presentation;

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
    let config_repo = ConfigRepository::new("config.toml");
    let config = config_repo.load();

    infrastructure::i18n::init(config.language.clone());

    let fs = Arc::new(LocalFileSystem);
    let history_manager = Arc::new(HistoryManager::new());

    let window = MainWindow::new("NextFiler", fs, history_manager, config_repo)?;
    window.run()?;

    Ok(())
}
