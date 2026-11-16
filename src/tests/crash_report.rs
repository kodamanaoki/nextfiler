//! Crash capture for the library test binary (#3087).
//!
//! A native fault (`0xC0000005` and the like) kills `cargo test --lib` without a panic message
//! or a `FAILED` line, and with 20 tests running in parallel the last printed name is not the
//! one that crashed. This module installs a top-level exception filter before `main` runs, so
//! the next occurrence leaves:
//!
//! - one line on stderr naming the faulting thread (libtest names each test thread after its
//!   test), the exception code and the fault address as `module+offset`, and
//! - a minidump next to the test binary in `crash-dumps\`, with thread information and the list
//!   of unloaded modules (a shell extension that COM unloaded while the shell still held one of
//!   its objects is one of the suspects of #3087).
//!
//! The filter returns `EXCEPTION_CONTINUE_SEARCH`, so the process still dies with the original
//! exception code and Windows Error Reporting still runs. It is compiled into the `--lib` test
//! binary only (`#[cfg(test)]`); the app and the integration-test binaries do not carry it.

use std::fmt::Write as _;
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MiniDumpWriteDump, SetUnhandledExceptionFilter,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    GetThreadDescription,
};
use windows::core::PCWSTR;

/// `EXCEPTION_CONTINUE_SEARCH`: let the default handling (WER, process exit) proceed.
const CONTINUE_SEARCH: i32 = 0;

/// Runs from the CRT's C++ initializer table, before libtest's `main` starts any test thread.
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INSTALL_CRASH_FILTER: extern "C" fn() = install;

extern "C" fn install() {
    // SAFETY: registering a process-wide filter has no preconditions; the previous filter is
    // none at this point (nothing else in the process installs one).
    unsafe { SetUnhandledExceptionFilter(Some(on_unhandled_exception)) };
}

/// The installed filter. Kept `pub(crate)` so the test below can compare against it.
pub(crate) unsafe extern "system" fn on_unhandled_exception(
    info: *const EXCEPTION_POINTERS,
) -> i32 {
    // SAFETY: the system passes a valid `EXCEPTION_POINTERS` for the faulting thread.
    let (code, address) = unsafe {
        match info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) {
            Some(record) => (
                record.ExceptionCode.0 as u32,
                record.ExceptionAddress as usize,
            ),
            None => (0, 0),
        }
    };
    let dump = write_minidump(info);
    let line = format!(
        "\n*** unhandled exception {code:#010X} at {} on thread '{}' (tid {}) — {}\n",
        describe_address(address),
        current_thread_name(),
        // SAFETY: no preconditions.
        unsafe { GetCurrentThreadId() },
        match &dump {
            Ok(path) => format!("minidump: {}", path.display()),
            Err(e) => format!("minidump failed: {e}"),
        }
    );
    // Write through the raw handle: `eprintln!` is captured by libtest per test, and the
    // `Stderr` lock may be held by the thread that is being torn down.
    let raw = std::io::stderr().as_raw_handle();
    // SAFETY: the handle stays owned by the process's stderr; `ManuallyDrop` never closes it.
    let mut file = std::mem::ManuallyDrop::new(unsafe {
        <std::fs::File as std::os::windows::io::FromRawHandle>::from_raw_handle(raw)
    });
    let _ = file.write_all(line.as_bytes());
    CONTINUE_SEARCH
}

/// `module.dll+0x1234` for an address inside a loaded module, the bare address otherwise.
pub(crate) fn describe_address(address: usize) -> String {
    let mut module = HMODULE::default();
    // SAFETY: `FROM_ADDRESS` reads `lpmodulename` as an address and does not dereference it;
    // `UNCHANGED_REFCOUNT` leaves nothing to release.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        )
    }
    .is_ok();
    if !found {
        return format!("{address:#x} (no module)");
    }
    let mut buf = [0u16; 1024];
    // SAFETY: `module` was just resolved and the buffer length is passed by the wrapper.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    let path = String::from_utf16_lossy(&buf[..len]);
    let name = path.rsplit('\\').next().unwrap_or(&path);
    let mut out = String::new();
    let _ = write!(out, "{name}+{:#x}", address - module.0 as usize);
    out
}

/// The thread description libtest set from the test name, or `?` when there is none.
fn current_thread_name() -> String {
    // SAFETY: the pseudo handle of the current thread is always valid. The returned buffer is
    // leaked on purpose: the process is about to die.
    match unsafe { GetThreadDescription(GetCurrentThread()) } {
        // SAFETY: on success the pointer is a NUL-terminated wide string.
        Ok(name) if !name.is_null() => unsafe { name.to_string() }.unwrap_or_else(|_| "?".into()),
        _ => "?".into(),
    }
}

/// Writes `crash-dumps\<exe stem>-<pid>-<tid>.dmp` next to the test binary.
fn write_minidump(info: *const EXCEPTION_POINTERS) -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe
        .parent()
        .ok_or("the test binary has no parent directory")?
        .join("crash-dumps");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // SAFETY: no preconditions.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = dir.join(format!("{stem}-{pid}-{tid}.dmp"));
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: tid,
        ExceptionPointers: info as *mut _,
        ClientPointers: false.into(),
    };
    // SAFETY: `file` is open for writing for the duration of the call, and `exception` points
    // into this process (`ClientPointers` false).
    unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            pid,
            HANDLE(file.as_raw_handle()),
            MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules,
            Some(&exception),
            None,
            None,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails when the `.CRT$XCU` initializer is dropped by the linker or never runs: the
    /// filter would then be missing and the next native fault would leave no trace again.
    #[test]
    fn crash_filter_is_installed_before_any_test_runs() {
        // SAFETY: the filter is swapped out and put back immediately; no other test touches it.
        let installed = unsafe {
            let previous = SetUnhandledExceptionFilter(None);
            SetUnhandledExceptionFilter(previous);
            previous
        };
        let installed = installed.map(|f| f as usize);
        assert_eq!(
            installed,
            Some(on_unhandled_exception as *const () as usize),
            "the crash filter is not the process's unhandled-exception filter; the current one \
             is at {}",
            installed.map_or_else(|| "null".to_string(), describe_address)
        );
    }

    /// The location must name the module and the offset inside it (#3087's crash was only
    /// traceable because WER recorded `shell32.dll+0x1b05c5`).
    #[test]
    fn fault_location_names_module_and_offset() {
        let exe = std::env::current_exe().unwrap();
        let exe_name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let address = describe_address as fn(usize) -> String as usize;
        let described = describe_address(address);
        assert!(
            described
                .to_ascii_lowercase()
                .starts_with(&format!("{}+0x", exe_name.to_ascii_lowercase())),
            "unexpected location {described:?} for {exe_name}"
        );
        assert!(describe_address(0).ends_with("(no module)"));
    }
}
