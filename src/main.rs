mod application;
mod domain;
mod infrastructure;
mod presentation;

use infrastructure::config_repository::ConfigRepository;
use presentation::window::MainWindow;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();

    // In the future, we will initialize Navigator here and pass it to Presentation layer
    // let fs = Arc::new(LocalFileSystem::new());
    // let navigator = Navigator::new(fs, PathBuf::from("C:\\"));

    let config_repo = ConfigRepository::new("config.toml");
    let config = config_repo.load();

    let window = MainWindow::new("NextFiler", config, config_repo)?;
    window.run()?;

    Ok(())
}
