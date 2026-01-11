mod domain;
mod application;
mod infrastructure;
mod presentation;

use presentation::window::MainWindow;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    
    // In the future, we will initialize Navigator here and pass it to Presentation layer
    // let fs = Arc::new(LocalFileSystem::new());
    // let navigator = Navigator::new(fs, PathBuf::from("C:\\"));

    let window = MainWindow::new("NextFiler")?;
    window.run()?;
    
    Ok(())
}
