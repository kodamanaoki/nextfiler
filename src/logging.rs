use log::{LevelFilter, Log, Metadata, Record};
use nextfiler::domain::log_url::shorten_urls_in;
use simplelog::{CombinedLogger, TermLogger, TerminalMode, WriteLogger};
use std::fs::File;
use std::panic::PanicHookInfo;

/// Starts logging to the terminal and to `logs\nextfiler.log` next to the executable
/// (`app_paths::log_dir`, #1398 — never relative to the current directory, which is `System32`
/// when Explorer starts a drive's verb).
///
/// The app is built for the GUI subsystem (#2998), so "the terminal" exists only when the parent
/// handed its standard handles over (`cargo run`, the `run-nextfiler` driver, a redirect). Started
/// from Explorer or a shortcut the terminal half writes nowhere, and the log file is the only
/// record — which is why panics are written there too ([`install_panic_hook`]).
///
/// The URLs in every line are shortened on the way out ([`ShortenUrls`], #3487).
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

    log::set_boxed_logger(build_logger(log_level, config, log_file))?;
    log::set_max_level(log_level);

    Ok(())
}

/// The logger of the app, with the log file given by the caller (for the test).
fn build_logger(
    log_level: LevelFilter,
    config: simplelog::Config,
    log_file: impl std::io::Write + Send + 'static,
) -> Box<dyn Log> {
    Box::new(ShortenUrls(CombinedLogger::new(vec![
        TermLogger::new(
            log_level,
            config.clone(),
            TerminalMode::Mixed,
            simplelog::ColorChoice::Auto,
        ),
        WriteLogger::new(log_level, config, log_file),
    ])))
}

/// Hands every record to the inner logger with its URLs shortened, so that a sharing link does not
/// stay in the log (#3487).
///
/// It is done here and not in each line, because the text of an error can contain a link and
/// hundreds of lines write an error.
struct ShortenUrls<L>(L);

impl<L: Log> Log for ShortenUrls<L> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        self.0.log(
            &Record::builder()
                .metadata(record.metadata().clone())
                .args(format_args!("{}", shorten_urls_in(&text)))
                .module_path(record.module_path())
                .file(record.file())
                .line(record.line())
                .build(),
        );
    }

    fn flush(&self) {
        self.0.flush();
    }
}

/// Records every panic in the log before the default report goes to stderr (#2998).
///
/// Under the GUI subsystem stderr is usually connected to nothing, so without this a panic that
/// ends the app leaves no trace. Panics that are caught and survived (`catch_unwind` around a job,
/// a preview handler, a rename) are recorded the same way.
///
/// The record does **not** go through the `log` facade: simplelog writes a record while holding
/// its logger's mutex, so a panic raised in there would make the hook lock that mutex again on the
/// same thread (a hang instead of a crash), and once the mutex is poisoned every later panic would
/// panic inside the hook (an abort). The hook opens the log file itself and also sends the report
/// to the debugger output, which needs no file at all. The URLs in the report are shortened as in
/// the other lines (#3487).
pub fn install_panic_hook() {
    install_panic_hook_with(|report| {
        use std::io::Write;
        use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
        use windows::core::HSTRING;

        let path = nextfiler::infrastructure::app_paths::log_dir().join("nextfiler.log");
        if let Ok(mut file) = File::options().create(true).append(true).open(path) {
            let _ = writeln!(file, "{} [ERROR] {report}", timestamp());
        }
        // SAFETY: a valid NUL-terminated wide string that lives during the call.
        unsafe { OutputDebugStringW(&HSTRING::from(format!("nextfiler: {report}\n"))) };
    });
}

/// The local time in the format the log lines use (`init`'s `set_time_format_custom`).
fn timestamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    now.format(time::macros::format_description!(
        "[year]-[month]-[day] [hour]:[minute]:[second]"
    ))
    .unwrap_or_default()
}

/// [`install_panic_hook`] with the destination of the report given by the caller (for the test).
///
/// The hook that was installed before is kept and called after `sink`, so the standard report on
/// stderr (and `RUST_BACKTRACE`) behaves as before.
fn install_panic_hook_with(sink: impl Fn(&str) + Send + Sync + 'static) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        sink(&shorten_urls_in(&panic_report(info)));
        previous(info);
    }));
}

/// One panic as text: the thread, the location, the message and a backtrace.
///
/// The backtrace is captured regardless of `RUST_BACKTRACE`: a panic in the field is reported from
/// the log file alone, and there is no second run to set the variable in.
fn panic_report(info: &PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("<unnamed>");
    let location = info
        .location()
        .map_or_else(|| "<unknown>".to_string(), ToString::to_string);
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string payload>");
    let backtrace = std::backtrace::Backtrace::force_capture();
    format!("panic in thread '{thread}' at {location}: {message}\n{backtrace}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// A log file in memory.
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Goes through the logger that `init` registers. Fails if a link is written to the log file in
    /// full, if the level is lost, or if a record below the level is written.
    #[test]
    fn the_logger_writes_the_shortened_text() {
        let file = Buffer::default();
        let logger = build_logger(
            LevelFilter::Info,
            simplelog::Config::default(),
            file.clone(),
        );
        for level in [log::Level::Warn, log::Level::Debug] {
            logger.log(
                &Record::builder()
                    .level(level)
                    .args(format_args!("listing failed: https://1drv.ms/f/EXAMPLE"))
                    .build(),
            );
        }
        let written = String::from_utf8(file.0.lock().unwrap().clone()).unwrap();
        assert_eq!(written.lines().count(), 1, "{written}");
        assert!(written.contains("[WARN]"), "{written}");
        assert!(
            written.ends_with("listing failed: https://1drv.ms/…\n"),
            "{written}"
        );
    }

    /// The report carries the message, the location and the thread, and the hook installed
    /// before still runs (the stderr report is not lost).
    ///
    /// Fails if the hook is not installed, drops one of the three, does not chain, or writes a
    /// sharing link in full (#3487). The panic hook is process-global, so the sink keeps only the
    /// probe thread's reports: a panic in another test of this binary running at the same time does
    /// not change the count.
    #[test]
    fn panic_hook_reports_message_and_location_then_chains_previous_hook() {
        let chained = Arc::new(AtomicBool::new(false));
        let chained_in_hook = Arc::clone(&chained);
        std::panic::set_hook(Box::new(move |_| {
            chained_in_hook.store(true, Ordering::SeqCst)
        }));

        let reports = Arc::new(Mutex::new(Vec::<String>::new()));
        let reports_in_sink = Arc::clone(&reports);
        install_panic_hook_with(move |report| {
            if std::thread::current().name() == Some("panic-probe-2998") {
                reports_in_sink.lock().unwrap().push(report.to_string())
            }
        });

        let result = std::thread::Builder::new()
            .name("panic-probe-2998".to_string())
            .spawn(|| panic!("boom {} https://1drv.ms/f/EXAMPLE", 2998))
            .unwrap()
            .join();
        // Restore the default hook for the rest of the process.
        let _ = std::panic::take_hook();

        assert!(result.is_err(), "the probe thread did not panic");
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 1, "{reports:?}");
        let report = &reports[0];
        assert!(report.contains("boom 2998"), "message missing: {report}");
        assert!(report.contains("logging.rs:"), "location missing: {report}");
        assert!(
            report.contains("https://1drv.ms/…") && !report.contains("f/EXAMPLE"),
            "the link is not shortened: {report}"
        );
        assert!(
            report.contains("'panic-probe-2998'"),
            "thread missing: {report}"
        );
        assert!(
            chained.load(Ordering::SeqCst),
            "the previous hook was not called"
        );
    }
}
