use log::LevelFilter;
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

/// Records every panic in the log before the default report goes to stderr (#2998).
///
/// Under the GUI subsystem stderr is usually connected to nothing, so without this a panic that
/// ends the app leaves no trace. Panics that are caught and survived (`catch_unwind` around a job,
/// a preview handler, a rename) are recorded the same way.
///
/// The record does **not** go through the `log` facade: simplelog formats a record while holding
/// its logger's mutex, so a panic raised inside a log argument's `Display` would make the hook
/// lock that mutex again on the same thread (a hang instead of a crash), and once the mutex is
/// poisoned every later panic would panic inside the hook (an abort). The hook opens the log file
/// itself and also sends the report to the debugger output, which needs no file at all.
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
        sink(&panic_report(info));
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

    /// The report carries the message, the location and the thread, and the hook installed
    /// before still runs (the stderr report is not lost).
    ///
    /// Fails if the hook is not installed, drops one of the three, or does not chain. The panic
    /// hook is process-global, so the sink keeps only the probe thread's reports: a panic in
    /// another test of this binary running at the same time does not change the count.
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
            .spawn(|| panic!("boom {}", 2998))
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
            report.contains("'panic-probe-2998'"),
            "thread missing: {report}"
        );
        assert!(
            chained.load(Ordering::SeqCst),
            "the previous hook was not called"
        );
    }
}
