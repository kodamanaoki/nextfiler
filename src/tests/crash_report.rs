//! Crash capture for the library test binary (#3087).
//!
//! A native fault (`0xC0000005` and the like) kills `cargo test --lib` without a panic message
//! or a `FAILED` line, and with 20 tests running in parallel the last printed name is not the
//! one that crashed. This module installs a top-level exception filter before `main` runs, so
//! the next occurrence leaves:
//!
//! - a line on stderr with the exception code, the raw fault address and the thread id;
//! - a line with the fault address as `module+offset` and the name of the faulting thread.
//!   libtest names each test thread after its test, so a fault on a test thread names the test;
//!   a fault on a thread the test or a library started (a worker, a shell or COM thread) names
//!   that thread or prints `?`, and the minidump's thread stacks are then where to look;
//! - a minidump next to the test binary in `crash-dumps\`, with thread information and the list
//!   of unloaded modules (a shell extension that COM unloaded while the shell still held one of
//!   its objects is one of the suspects of #3087), and a line with its path.
//!
//! The process is in an unknown state (the heap may be corrupt, another thread may hold the
//! loader lock), so the steps go from the safest to the riskiest. The first line is formatted in
//! a stack buffer with no other API call. The second resolves the module (loader lock) and reads
//! the thread description, which `GetThreadDescription` allocates on the heap. The minidump comes
//! last. A step that hangs or faults costs only the lines after it.
//!
//! The filter returns `EXCEPTION_CONTINUE_SEARCH`, so the process still dies with the original
//! exception code and Windows Error Reporting still runs. It is compiled into the `--lib` test
//! binary only (`#[cfg(test)]`); the app and the integration-test binaries do not carry it.

use std::fmt::{self, Write as _};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Storage::FileSystem::WriteFile;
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
    // SAFETY: registering a process-wide filter has no preconditions. This crate installs no
    // other filter; a DLL loaded later (a shell extension) could still replace it, which
    // `crash_filter_is_installed_before_any_test_runs` reports with the replacing module.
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
    // SAFETY: no preconditions.
    let tid = unsafe { GetCurrentThreadId() };

    // 1. The code, the raw address and the tid: no heap, no lock, no other API call.
    let mut line = StackLine::new();
    let _ = write_fault_line(&mut line, code, address, tid);
    write_stderr(line.as_bytes());

    // 2. The module and the thread name. Resolving the module takes the loader lock and
    //    `GetThreadDescription` allocates, so this may not get out; line 1 already did.
    let mut line = StackLine::new();
    let _ = write_detail_line(&mut line, address, CurrentThreadName);
    write_stderr(line.as_bytes());

    // 3. The minidump, which allocates and takes locks.
    let mut line = StackLine::new();
    let _ = match current_dump_dir().and_then(|dir| write_minidump_to(&dir, info)) {
        Ok(path) => writeln!(line, "*** minidump: {}", path.display()),
        Err(e) => writeln!(line, "*** minidump failed: {e}"),
    };
    write_stderr(line.as_bytes());
    CONTINUE_SEARCH
}

/// Writes straight to the process's stderr handle: `eprintln!` is captured by libtest per test,
/// and the `Stderr` lock may be held by the thread that is being torn down. The text is ASCII
/// apart from names and paths, so a console in another code page garbles at most those.
fn write_stderr(bytes: &[u8]) {
    let handle = HANDLE(std::io::stderr().as_raw_handle());
    // SAFETY: the handle is the process's stderr and outlives the call; the buffer is valid.
    let _ = unsafe { WriteFile(handle, Some(bytes), None, None) };
}

/// A fixed-size line buffer; text past its end is dropped rather than allocated.
struct StackLine {
    buf: [u8; 1024],
    len: usize,
}

impl StackLine {
    fn new() -> Self {
        Self {
            buf: [0; 1024],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl fmt::Write for StackLine {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let take = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// Where a thread's name comes from; the filter reads the current thread's description, the
/// tests pass a fixed one.
trait ThreadName {
    fn write_to(self, out: &mut impl fmt::Write) -> fmt::Result;
}

/// The thread description libtest set from the test name; `?` when there is none or it is
/// empty.
struct CurrentThreadName;

impl ThreadName for CurrentThreadName {
    fn write_to(self, out: &mut impl fmt::Write) -> fmt::Result {
        // SAFETY: the pseudo handle of the current thread is always valid. The returned buffer
        // is leaked on purpose: the process is about to die.
        match unsafe { GetThreadDescription(GetCurrentThread()) } {
            // SAFETY: on success the pointer is a NUL-terminated wide string.
            Ok(p) if !p.is_null() => write_wide_or_placeholder(out, unsafe { p.as_wide() }),
            _ => out.write_char('?'),
        }
    }
}

impl ThreadName for &[u16] {
    fn write_to(self, out: &mut impl fmt::Write) -> fmt::Result {
        write_wide_or_placeholder(out, self)
    }
}

fn write_wide_or_placeholder(out: &mut impl fmt::Write, wide: &[u16]) -> fmt::Result {
    if wide.is_empty() {
        return out.write_char('?');
    }
    write_wide(out, wide)
}

fn write_wide(out: &mut impl fmt::Write, wide: &[u16]) -> fmt::Result {
    for c in char::decode_utf16(wide.iter().copied()) {
        out.write_char(c.unwrap_or(char::REPLACEMENT_CHARACTER))?;
    }
    Ok(())
}

/// `*** unhandled exception 0xC0000005 at 0x7ff612345678 (tid 42)`: formatting only.
fn write_fault_line(out: &mut impl fmt::Write, code: u32, address: usize, tid: u32) -> fmt::Result {
    writeln!(
        out,
        "\n*** unhandled exception {code:#010X} at {address:#x} (tid {tid})"
    )
}

/// `*** in module.dll+0x1234 on thread 'name'`.
fn write_detail_line(
    out: &mut impl fmt::Write,
    address: usize,
    thread: impl ThreadName,
) -> fmt::Result {
    out.write_str("*** in ")?;
    write_location(out, address)?;
    out.write_str(" on thread '")?;
    thread.write_to(out)?;
    out.write_str("'\n")
}

/// `module.dll+0x1234` for an address inside a loaded module, the bare address otherwise.
fn write_location(out: &mut impl fmt::Write, address: usize) -> fmt::Result {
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
        return write!(out, "{address:#x} (no module)");
    }
    let mut buf = [0u16; 1024];
    // SAFETY: `module` was just resolved and the buffer length is passed by the wrapper.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    let path = &buf[..len];
    let name_start = path
        .iter()
        .rposition(|&c| c == u16::from(b'\\'))
        .map_or(0, |i| i + 1);
    write_wide(out, &path[name_start..])?;
    write!(out, "+{:#x}", address - module.0 as usize)
}

/// `describe_address` as a `String`, for messages outside the filter.
pub(crate) fn describe_address(address: usize) -> String {
    let mut out = String::new();
    let _ = write_location(&mut out, address);
    out
}

/// `crash-dumps\` next to the test binary.
fn current_dump_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe
        .parent()
        .ok_or("the test binary has no parent directory")?
        .join("crash-dumps"))
}

/// Writes `<dir>\<exe stem>-<pid>-<tid>.dmp` for the exception in `info`.
fn write_minidump_to(dir: &Path, info: *const EXCEPTION_POINTERS) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // SAFETY: no preconditions.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let stem = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "test".into());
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
    use windows::Win32::Foundation::NTSTATUS;
    use windows::Win32::System::Diagnostics::Debug::{
        CONTEXT, EXCEPTION_RECORD, RtlCaptureContext,
    };

    /// Fails when the `.CRT$XCU` initializer is dropped by the linker or never runs, or when a
    /// DLL replaced the filter: the next native fault would then leave no trace again.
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
        let exe_name = exe
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        let address = describe_address as fn(usize) -> String as usize;
        let described = describe_address(address);
        assert!(
            described
                .to_ascii_lowercase()
                .starts_with(&format!("{exe_name}+0x")),
            "unexpected location {described:?} for {exe_name}"
        );
        assert!(describe_address(0).ends_with("(no module)"));
    }

    /// The first line carries the code, the raw address and the tid; the second the location
    /// and the thread name, where an unnamed thread prints `?` rather than empty quotes.
    #[test]
    fn report_lines_name_code_address_location_and_thread() {
        let mut line = StackLine::new();
        write_fault_line(&mut line, 0xC000_0005, 0x7ff6_1234_5678, 42).unwrap();
        assert_eq!(
            std::str::from_utf8(line.as_bytes()).unwrap(),
            "\n*** unhandled exception 0xC0000005 at 0x7ff612345678 (tid 42)\n"
        );

        let name: Vec<u16> = "tests::some::test".encode_utf16().collect();
        let mut line = StackLine::new();
        write_detail_line(&mut line, 0, name.as_slice()).unwrap();
        assert_eq!(
            std::str::from_utf8(line.as_bytes()).unwrap(),
            "*** in 0x0 (no module) on thread 'tests::some::test'\n"
        );

        let mut line = StackLine::new();
        write_detail_line(&mut line, 0, [].as_slice()).unwrap();
        assert!(
            std::str::from_utf8(line.as_bytes())
                .unwrap()
                .ends_with("on thread '?'\n")
        );
    }

    /// The buffer drops what does not fit instead of growing (no allocation in the filter).
    #[test]
    fn stack_line_truncates_instead_of_growing() {
        let mut line = StackLine::new();
        let long = "x".repeat(2000);
        line.write_str(&long).unwrap();
        assert_eq!(line.as_bytes().len(), 1024);
    }

    /// The dump the filter writes is a real minidump with the exception and thread-info
    /// streams; a wrong `MINIDUMP_EXCEPTION_INFORMATION` or dump type fails here instead of at
    /// the next real crash.
    #[test]
    fn minidump_records_the_exception_and_thread_info() {
        #[repr(C, align(16))]
        struct AlignedContext(CONTEXT);

        // SAFETY: `CONTEXT` is plain data; `RtlCaptureContext` fills it for this thread.
        let mut context: AlignedContext = unsafe { std::mem::zeroed() };
        unsafe { RtlCaptureContext(&mut context.0) };
        let mut record = EXCEPTION_RECORD {
            ExceptionCode: NTSTATUS(0xE000_3087_u32 as i32),
            ExceptionAddress: minidump_records_the_exception_and_thread_info as *mut _,
            ..Default::default()
        };
        let pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context.0,
        };
        let dir = tempfile::tempdir().unwrap();

        let path = write_minidump_to(dir.path(), &pointers).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        assert_eq!(&bytes[..4], b"MDMP", "not a minidump");
        let (count, directory) = (u32_at(8) as usize, u32_at(12) as usize);
        let streams: Vec<(u32, usize)> = (0..count)
            .map(|i| {
                (
                    u32_at(directory + 12 * i),
                    u32_at(directory + 12 * i + 8) as usize,
                )
            })
            .collect();
        const EXCEPTION_STREAM: u32 = 6;
        const THREAD_INFO_LIST_STREAM: u32 = 17;
        let exception = streams
            .iter()
            .find(|(kind, _)| *kind == EXCEPTION_STREAM)
            .map(|&(_, rva)| rva)
            .expect("no exception stream");
        // MINIDUMP_EXCEPTION_STREAM: ThreadId, alignment, then ExceptionCode.
        assert_eq!(u32_at(exception + 8), 0xE000_3087);
        assert!(
            streams
                .iter()
                .any(|(kind, _)| *kind == THREAD_INFO_LIST_STREAM),
            "no thread-info stream: {streams:?}"
        );
    }
}
