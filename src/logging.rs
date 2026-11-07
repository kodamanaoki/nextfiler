use log::LevelFilter;
use simplelog::{CombinedLogger, TermLogger, TerminalMode, WriteLogger};
use std::fs::File;

/// Starts logging to the terminal and to `logs\nextfiler.log` next to the executable
/// (`app_paths::log_dir`, #1398 — never relative to the current directory, which is `System32`
/// when Explorer starts a drive's verb).
pub fn init() -> Result<(), Box<dyn std::error::Error>> {
    let log_dir = nextfiler::infrastructure::app_paths::log_dir();
    if !log_dir.exists() {
        std::fs::create_dir(&log_dir)?;
    }

    let log_file_path = log_dir.join("nextfiler.log");
    let log_file = File::options()
        .create(true)
        .append(true)
        .open(log_file_path)?;

    let log_level = if let Ok(rust_log) = std::env::var("RUST_LOG") {
        let rust_log = rust_log.to_lowercase();
        if rust_log.contains("trace") {
            LevelFilter::Trace
        } else if rust_log.contains("debug") {
            LevelFilter::Debug
        } else if rust_log.contains("info") {
            LevelFilter::Info
        } else if rust_log.contains("warn") {
            LevelFilter::Warn
        } else if rust_log.contains("error") {
            LevelFilter::Error
        } else {
            LevelFilter::Info
        }
    } else {
        LevelFilter::Info
    };

    let config = simplelog::ConfigBuilder::new()
        .set_time_format_custom(time::macros::format_description!(
            "[year]-[month]-[day] [hour]:[minute]:[second]"
        ))
        .set_time_offset_to_local()
        .unwrap_or_else(|v| v)
        .build();

    CombinedLogger::init(vec![
        TermLogger::new(
            log_level,
            config.clone(),
            TerminalMode::Mixed,
            simplelog::ColorChoice::Auto,
        ),
        WriteLogger::new(log_level, config, log_file),
    ])?;

    Ok(())
}
