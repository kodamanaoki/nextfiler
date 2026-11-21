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
//!   its objects is one of the suspects of #3087), and a line with its path. A second copy of
//!   the test binary writes it from outside, since a process that dumps itself can hang (#3136).
//!   The faulting thread's context in it is the one at the fault, but the other threads keep
//!   running until that copy has started (hundreds of milliseconds to seconds), so their stacks
//!   are from a little later: a worker may have moved on or exited by then. If every test
//!   finishes in that time, libtest's `main` returns 0 and the process starts to exit before the
//!   dump is done. An exit hook (`exit_with_the_crash_code`) then ends it with the exception code,
//!   so the run still fails; only the dump line is missing.
//!
//! A vectored handler also reports every access violation **first-chance**, before any frame
//! can handle it, as a `*** first-chance exception` line and the same `*** in` line (#3176). A
//! fault inside a shell or COM call can be caught there and end the process with the same code
//! while the filter never runs; those runs then leave only these two lines. An address in a
//! module that has been unloaded is named as `unloaded module.dll+offset (unverified)` from the
//! loader's unload trace, which is what code COM unloaded under a running call looks like. The
//! trace is read without the loader's lock, so the name is a candidate, not a fact.
//!
//! The process is in an unknown state (the heap may be corrupt, another thread may hold the
//! loader lock), so the steps go from the safest to the riskiest. The first line is formatted in
//! a stack buffer with no other API call. The second names the module and the thread with system
//! calls into stack buffers, taking no lock and allocating nothing (the first-chance handler runs
//! it on a thread that may recover, so it must not wait for the loader lock). The minidump comes
//! last. A step that hangs or faults costs only the lines after it. The dump's deadline covers
//! only the wait for the helper: starting it takes `std`'s process-creation lock and allocates,
//! so a fault on a thread that held either can still hang there.
//!
//! The filter returns `EXCEPTION_CONTINUE_SEARCH`, so the process still dies with the original
//! exception code and Windows Error Reporting still runs. It is compiled into the `--lib` test
//! binary only (`#[cfg(test)]`); the app and the integration-test binaries do not carry it.

use std::fmt::{self, Write as _};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION,
    MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules, MiniDumpWriteDump, ReadProcessMemory,
    SetUnhandledExceptionFilter,
};
use windows::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::Threading::{
    ExitProcess, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, TerminateProcess, WaitForSingleObject,
};

/// `EXCEPTION_CONTINUE_SEARCH`: let the default handling (WER, process exit) proceed.
const CONTINUE_SEARCH: i32 = 0;

/// Runs from the CRT's C++ initializer table, before libtest's `main` starts any test thread.
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INSTALL_CRASH_FILTER: extern "C" fn() = install;

extern "C" fn install() {
    // A copy of this binary started by `write_minidump_out_of_process` writes the dump and exits
    // here, before libtest's `main`, so it runs no test.
    if let Some(request) = std::env::var_os(DUMP_HELPER_ENV) {
        let code = match run_dump_helper(&request.to_string_lossy()) {
            Ok(()) => 0,
            Err(e) => {
                write_stderr(format!("dump helper: {e}\n").as_bytes());
                1
            }
        };
        // SAFETY: no preconditions; nothing else runs in the helper.
        unsafe { ExitProcess(code) };
    }
    // SAFETY: registering a process-wide filter has no preconditions. This crate installs no
    // other filter; a DLL loaded later (a shell extension) could still replace it, which
    // `crash_filter_is_installed_before_any_test_runs` reports with the replacing module.
    unsafe { SetUnhandledExceptionFilter(Some(on_unhandled_exception)) };
    // SAFETY: registering a vectored handler has no preconditions; it is never removed.
    unsafe { AddVectoredExceptionHandler(1, Some(on_first_chance)) };
    // SAFETY: registers a plain `extern "C"` function with the CRT; it runs on a normal exit
    // (`main` returning), not on `ExitProcess` or a crash.
    unsafe { atexit(exit_with_the_crash_code) };
}

unsafe extern "C" {
    /// The CRT's exit-hook registration (`exit` runs the hooks after `main` returns).
    fn atexit(hook: extern "C" fn()) -> i32;
}

/// The exception code of the first unhandled exception, 0 while there has been none.
static CRASH_CODE: AtomicU32 = AtomicU32::new(0);

/// Records that an unhandled exception is being reported. Only an atomic store, so the filter can
/// call it before anything else.
fn mark_crashed(code: u32) {
    let code = if code == 0 { 1 } else { code };
    let _ = CRASH_CODE.compare_exchange(0, code, Ordering::SeqCst, Ordering::SeqCst);
}

/// The exit hook. libtest waits only for its test threads, so when a thread a test started
/// faults and every test finishes while the filter is still waiting for the dump, `main` returns
/// 0 and the run would pass with a crash in it (#3136 review). This ends the process with the
/// exception code instead.
extern "C" fn exit_with_the_crash_code() {
    let code = CRASH_CODE.load(Ordering::SeqCst);
    if code == 0 {
        return;
    }
    let mut line = StackLine::new();
    let _ = writeln!(
        line,
        "*** exiting with {code:#010X}: the tests finished while the crash above was being \
         reported"
    );
    write_stderr(line.as_bytes());
    // SAFETY: terminating the current process has no preconditions.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code) };
}

/// `STATUS_ACCESS_VIOLATION`, the only code the first-chance handler reports.
const ACCESS_VIOLATION: u32 = 0xC000_0005;

/// How many first-chance access violations are reported per process; later ones are dropped,
/// so a loop of handled faults cannot flood the output.
const FIRST_CHANCE_REPORTS: u32 = 4;

/// The first-chance access violations reported so far.
static FIRST_CHANCE_SEEN: AtomicU32 = AtomicU32::new(0);

/// The vectored handler: reports an access violation before any frame handles it (#3176).
///
/// A fault inside a shell or COM call can be caught by a handler in that call, which then ends
/// the process with the same `0xC0000005` without the unhandled-exception filter ever running;
/// `fs_invalidation_controller`'s crashes left nothing in 11 of 11 runs that way. This sees the
/// fault first, so such a run still names the faulting module and test. It also sees faults that
/// are handled and harmless, which is why the line says "first-chance": a run that passes may
/// print one. A full `cargo test --lib` printed none (13,024 tests, 2026-11-21). It writes the
/// same two lines as the filter's first steps, with no lock and no allocation (see
/// [`write_location`]), and nothing heavier; the dump is left to the
/// filter.
unsafe extern "system" fn on_first_chance(info: *mut EXCEPTION_POINTERS) -> i32 {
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
    if code != ACCESS_VIOLATION
        || FIRST_CHANCE_SEEN.fetch_add(1, Ordering::SeqCst) >= FIRST_CHANCE_REPORTS
    {
        return CONTINUE_SEARCH;
    }
    // SAFETY: no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let mut line = StackLine::new();
    let _ = write_first_chance_line(&mut line, code, address, tid);
    write_stderr(line.as_bytes());
    let mut line = StackLine::new();
    let _ = write_detail_line(&mut line, address, CurrentThreadName);
    write_stderr(line.as_bytes());
    CONTINUE_SEARCH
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
    mark_crashed(code);
    // SAFETY: no preconditions.
    let tid = unsafe { GetCurrentThreadId() };

    // 1. The code, the raw address and the tid: no heap, no lock, no other API call.
    let mut line = StackLine::new();
    let _ = write_fault_line(&mut line, code, address, tid);
    write_stderr(line.as_bytes());

    // 2. The module and the thread name, read by system calls into stack buffers (no lock, no
    //    heap). A corrupt structure can still fault here; line 1 already got out.
    let mut line = StackLine::new();
    let _ = write_detail_line(&mut line, address, CurrentThreadName);
    write_stderr(line.as_bytes());

    // 3. The minidump, which allocates and starts a process. It is written by another process
    //    (see `write_minidump_out_of_process`): written from here, it could wait forever on a
    //    lock held by a thread it suspended, and the dying process would hang instead (#3136).
    let mut line = StackLine::new();
    let _ = match current_dump_dir().and_then(|dir| write_minidump_out_of_process(&dir, info)) {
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

windows_core::link!("ntdll.dll" "system" fn NtQueryInformationThread(
    thread: HANDLE,
    class: u32,
    info: *mut core::ffi::c_void,
    length: u32,
    returned: *mut u32
) -> i32);

windows_core::link!("ntdll.dll" "system" fn NtQueryVirtualMemory(
    process: HANDLE,
    address: *const core::ffi::c_void,
    class: u32,
    info: *mut core::ffi::c_void,
    length: usize,
    returned: *mut usize
) -> i32);

/// `THREADINFOCLASS::ThreadNameInformation`: a `UNICODE_STRING` with the description.
const THREAD_NAME_INFORMATION: u32 = 38;

/// `MEMORY_INFORMATION_CLASS::MemoryMappedFilenameInformation`: a `UNICODE_STRING` with the
/// NT path of the file mapped at an address.
const MEMORY_MAPPED_FILENAME_INFORMATION: u32 = 2;

/// A stack buffer for an NT query that returns a `UNICODE_STRING` followed by its characters.
#[repr(C, align(8))]
struct UnicodeStringBuffer([u8; 2048]);

impl UnicodeStringBuffer {
    fn new() -> Self {
        Self([0; 2048])
    }

    /// The string the query wrote. The 64-bit `UNICODE_STRING` holds `Length` (bytes) at 0, and
    /// the query puts the characters right after it, at 16. Its `Buffer` field is not used: it
    /// holds the address the buffer had during the query, and the buffer may have moved since
    /// (it is returned by value). `None` if the length does not fit.
    fn as_wide(&self) -> Option<&[u16]> {
        const TEXT: usize = 16;
        let bytes = u16::from_le_bytes([self.0[0], self.0[1]]) as usize;
        if !bytes.is_multiple_of(2) || TEXT + bytes > self.0.len() {
            return None;
        }
        // SAFETY: the range lies inside the buffer, which is 8-aligned, so `TEXT` is aligned
        // for `u16`.
        Some(unsafe {
            std::slice::from_raw_parts(self.0.as_ptr().add(TEXT) as *const u16, bytes / 2)
        })
    }
}

impl ThreadName for CurrentThreadName {
    /// Reads the description with a system call into a stack buffer: no heap and no lock, so
    /// the first-chance handler can call it on a thread that holds either (#3176 review;
    /// `GetThreadDescription` allocates its result on the heap).
    fn write_to(self, out: &mut impl fmt::Write) -> fmt::Result {
        let mut buffer = UnicodeStringBuffer::new();
        // SAFETY: the pseudo handle of the current thread is always valid; the buffer and its
        // length are passed together.
        let status = unsafe {
            NtQueryInformationThread(
                GetCurrentThread(),
                THREAD_NAME_INFORMATION,
                buffer.0.as_mut_ptr().cast(),
                buffer.0.len() as u32,
                std::ptr::null_mut(),
            )
        };
        match (status >= 0).then(|| buffer.as_wide()).flatten() {
            Some(name) => write_wide_or_placeholder(out, name),
            None => out.write_char('?'),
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

/// `*** first-chance exception 0xC0000005 at 0x7ff612345678 (tid 42)`: formatting only.
fn write_first_chance_line(
    out: &mut impl fmt::Write,
    code: u32,
    address: usize,
    tid: u32,
) -> fmt::Result {
    writeln!(
        out,
        "\n*** first-chance exception {code:#010X} at {address:#x} (tid {tid})"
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

/// `module.dll+0x1234` for an address inside a loaded module, `unloaded module.dll+0x1234
/// (unverified)` for one inside a module unloaded since, the bare address otherwise.
///
/// Every step is a system call into a stack buffer: no loader lock and no heap (#3176 review).
/// The first-chance handler runs on a thread that may hold either while another thread waits
/// for it under the loader lock, and the fault it reports may be one the thread recovers from,
/// so waiting here for the loader lock (`GetModuleHandleExW`) could hang a healthy run.
fn write_location(out: &mut impl fmt::Write, address: usize) -> fmt::Result {
    if let Some((base, name)) = mapped_image_at(address)
        && let Some(path) = name.as_wide()
    {
        let name_start = path
            .iter()
            .rposition(|&c| c == u16::from(b'\\'))
            .map_or(0, |i| i + 1);
        write_wide(out, &path[name_start..])?;
        return write!(out, "+{:#x}", address - base);
    }
    match unloaded_module_at(address) {
        Some((name, offset)) => {
            // A candidate, not a fact: the slot may have been half rewritten (see
            // `copy_own_memory_stable`), so the line says so.
            out.write_str("unloaded ")?;
            write_wide(out, name.as_slice())?;
            write!(out, "+{offset:#x} (unverified)")
        }
        None => write!(out, "{address:#x} (no module)"),
    }
}

/// The base of the image mapped at `address` and the NT path of its file, from the memory
/// manager rather than the loader's module list. An image's allocation base is its load
/// address.
fn mapped_image_at(address: usize) -> Option<(usize, UnicodeStringBuffer)> {
    let mut region = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: the out-buffer and its size are passed together; any address may be queried.
    let written = unsafe {
        VirtualQuery(
            Some(address as *const core::ffi::c_void),
            &mut region,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written == 0 || region.Type != MEM_IMAGE || region.AllocationBase.is_null() {
        return None;
    }
    let base = region.AllocationBase as usize;
    let mut name = UnicodeStringBuffer::new();
    // SAFETY: the buffer and its length are passed together.
    let status = unsafe {
        NtQueryVirtualMemory(
            GetCurrentProcess(),
            base as *const core::ffi::c_void,
            MEMORY_MAPPED_FILENAME_INFORMATION,
            name.0.as_mut_ptr().cast(),
            name.0.len(),
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some((base, name))
}

/// Copies `out.len()` bytes at `address` of this process through the kernel. Memory the loader
/// may be writing on another thread is read this way, not through a Rust reference or pointer,
/// which would be a data race (#3176 review). A torn copy is possible; the caller compares two.
fn copy_own_memory(address: usize, out: &mut [u8]) -> bool {
    let mut read = 0usize;
    // SAFETY: the destination and its length are passed together; the kernel validates the
    // source range and fails instead of faulting.
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const core::ffi::c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            Some(&mut read),
        )
    }
    .is_ok()
        && read == out.len()
}

/// [`copy_own_memory`] twice, accepting the bytes only when both copies agree, so an entry that
/// the loader was rewriting between them is skipped rather than half read. It cannot tell a
/// record the loader paused in the middle of writing (both copies then agree on the half-written
/// state), so a name read this way is a candidate: the report marks it `(unverified)` (#3176
/// review).
fn copy_own_memory_stable(address: usize, out: &mut [u8]) -> bool {
    let mut second = [0u8; 128];
    let Some(second) = second.get_mut(..out.len()) else {
        return false;
    };
    copy_own_memory(address, out) && copy_own_memory(address, second) && *out == *second
}

windows_core::link!("ntdll.dll" "system" fn RtlGetUnloadEventTraceEx(
    element_size: *mut *mut u32,
    element_count: *mut *mut u32,
    event_trace: *mut *mut core::ffi::c_void
));

/// The name the loader recorded for an image, as `RTL_UNLOAD_EVENT_TRACE.ImageName` holds it.
type ImageName = [u16; 32];

/// A module name that stops at its NUL, without allocating.
struct UnloadedName {
    name: ImageName,
    len: usize,
}

impl UnloadedName {
    fn as_slice(&self) -> &[u16] {
        &self.name[..self.len]
    }
}

/// The module that last occupied `address` before it was unloaded, and the offset inside it,
/// from the loader's ring of the last unloads (`RtlGetUnloadEventTraceEx`). Code that COM
/// unloaded while a shell call was still in it shows up as an address in no module (#3176:
/// `thumbcache.dll`); this names it. The loader writes the trace under its own lock, which a
/// fault handler must not wait for, so every value is copied through the kernel
/// ([`copy_own_memory_stable`]) with no lock and no allocation.
fn unloaded_module_at(address: usize) -> Option<(UnloadedName, usize)> {
    // `RTL_UNLOAD_EVENT_TRACE`: BaseAddress, SizeOfImage, Sequence, TimeDateStamp, CheckSum,
    // ImageName[32], Version[2]. The element size comes from ntdll, so a longer entry in a later
    // Windows still lines up.
    const BASE: usize = 0;
    const SIZE: usize = 8;
    const SEQUENCE: usize = 16;
    const NAME: usize = 28;
    // The offsets above are those of the 64-bit layout, the only targets this crate builds for.
    const _: () = assert!(std::mem::size_of::<usize>() == 8);
    let mut element_size: *mut u32 = std::ptr::null_mut();
    let mut element_count: *mut u32 = std::ptr::null_mut();
    let mut trace: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: the three out-pointers are valid; ntdll fills them with pointers to its own
    // variables, which live as long as the process.
    unsafe { RtlGetUnloadEventTraceEx(&mut element_size, &mut element_count, &mut trace) };
    if element_size.is_null() || element_count.is_null() || trace.is_null() {
        return None;
    }
    // `event_trace` receives the address of ntdll's variable that points to the array, not the
    // array itself (measured: its first 8 bytes are a heap address).
    let mut size = [0u8; 4];
    let mut count = [0u8; 4];
    let mut array = [0u8; 8];
    if !copy_own_memory_stable(element_size as usize, &mut size)
        || !copy_own_memory_stable(element_count as usize, &mut count)
        || !copy_own_memory_stable(trace as usize, &mut array)
    {
        return None;
    }
    let (size, count, array) = (
        u32::from_le_bytes(size) as usize,
        u32::from_le_bytes(count) as usize,
        usize::from_le_bytes(array),
    );
    let mut entry = [0u8; 128];
    if array == 0 || size < NAME + std::mem::size_of::<ImageName>() || size > entry.len() {
        return None;
    }
    let entry = &mut entry[..size];
    let mut found: Option<(u32, UnloadedName, usize)> = None;
    for i in 0..count {
        if !copy_own_memory_stable(array + i * size, entry) {
            continue;
        }
        let usize_at = |o: usize| usize::from_le_bytes(entry[o..o + 8].try_into().unwrap());
        let (base, image_size) = (usize_at(BASE), usize_at(SIZE));
        let sequence = u32::from_le_bytes(entry[SEQUENCE..SEQUENCE + 4].try_into().unwrap());
        let mut name: ImageName = [0; 32];
        for (k, c) in name.iter_mut().enumerate() {
            *c = u16::from_le_bytes([entry[NAME + 2 * k], entry[NAME + 2 * k + 1]]);
        }
        if base == 0 || address < base || address - base >= image_size {
            continue;
        }
        // The same range can hold several unloads; the latest one is the module that was there.
        if found.as_ref().is_some_and(|(seen, _, _)| *seen >= sequence) {
            continue;
        }
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        found = Some((sequence, UnloadedName { name, len }, address - base));
    }
    found.map(|(_, name, offset)| (name, offset))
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

/// Set on the helper copy of the test binary: `<pid>;<tid>;<EXCEPTION_POINTERS address>;<path>`.
const DUMP_HELPER_ENV: &str = "NEXTFILER_CRASH_DUMP_HELPER";

/// How long the dumping thread waits for the helper before giving up on the dump.
const DUMP_HELPER_DEADLINE_MS: u32 = 60_000;

/// How long to wait for the helper to end after killing it at the deadline.
const HELPER_KILL_WAIT_MS: u32 = 5_000;

/// Writes `<dir>\<exe stem>-<pid>-<tid>.dmp` for the exception in `info`, which must point into
/// this process and stay valid until this returns.
///
/// The dump is written by a second copy of this binary (`install` hands it to
/// `run_dump_helper`), never by this process. Writing a minidump of one's own process suspends
/// every other thread, and when one of them holds the process heap's lock or the loader lock,
/// the writer waits for it forever: with 16 threads allocating, the 12th of 300 dumps never
/// returned; with 16 threads calling `GetModuleHandleW` and `current_exe`, the first one did
/// not (#3136). Either way the dump file stayed at 0 bytes. A writer in another process takes
/// none of this process's locks. It is still given a deadline, after which it is killed and the
/// dump reported as failed, so a stuck writer costs a minute, not the run.
fn write_minidump_out_of_process(
    dir: &Path,
    info: *const EXCEPTION_POINTERS,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // SAFETY: no preconditions.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let stem = exe
        .file_stem()
        .map_or_else(|| "test".into(), |s| s.to_string_lossy().into_owned());
    let path = dir.join(format!("{stem}-{pid}-{tid}.dmp"));
    run_helper(
        &exe,
        &format!("{pid};{tid};{};{}", info as usize, path.display()),
    )?;
    Ok(path)
}

/// Starts the helper with `request` and waits for it, up to `DUMP_HELPER_DEADLINE_MS`.
fn run_helper(exe: &Path, request: &str) -> Result<(), String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new(exe)
        .env(DUMP_HELPER_ENV, request)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the dump helper: {e}"))?;
    // SAFETY: the handle belongs to `child`, which outlives the wait.
    let waited =
        unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), DUMP_HELPER_DEADLINE_MS) };
    if waited != WAIT_OBJECT_0 {
        let _ = child.kill();
        // `TerminateProcess` is asynchronous: a helper with I/O stuck on the dump file does not
        // end until that I/O does, so this wait is bounded too and the child is left behind
        // (`Child` does not wait on drop) rather than waited for without end.
        // SAFETY: as above.
        let _ = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), HELPER_KILL_WAIT_MS) };
        return Err(format!(
            "the dump helper did not finish within {DUMP_HELPER_DEADLINE_MS} ms"
        ));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(());
    }
    let mut message = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut message);
    }
    Err(format!(
        "the dump helper failed ({status}): {}",
        message.trim()
    ))
}

/// The helper side: parses the request `write_minidump_out_of_process` passed and writes the
/// dump of the requesting process.
fn run_dump_helper(request: &str) -> Result<(), String> {
    let mut parts = request.splitn(4, ';');
    let mut next = |what: &str| {
        parts
            .next()
            .ok_or_else(|| format!("the request {request:?} has no {what}"))
    };
    fn parse<T: std::str::FromStr<Err: fmt::Display>>(s: &str) -> Result<T, String> {
        s.parse().map_err(|e| format!("{s:?}: {e}"))
    }
    let pid: u32 = parse(next("pid")?)?;
    let tid: u32 = parse(next("tid")?)?;
    let info: usize = parse(next("exception address")?)?;
    let path = PathBuf::from(next("path")?);
    dump_process(pid, tid, info, &path)
}

/// Writes the minidump of process `pid`, where the exception happened on thread `tid` and
/// `info` is the address of its `EXCEPTION_POINTERS` in that process. The only caller of
/// `MiniDumpWriteDump` in the crate (`minidump_is_written_by_one_function_only`), and it refuses
/// its own process: see `write_minidump_out_of_process` for why.
fn dump_process(pid: u32, tid: u32, info: usize, path: &Path) -> Result<(), String> {
    // SAFETY: no preconditions.
    if pid == unsafe { GetCurrentProcessId() } {
        return Err(format!(
            "refusing to dump process {pid}, which is this process (#3136)"
        ));
    }
    // SAFETY: no preconditions; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
        .map_err(|e| format!("cannot open process {pid}: {e}"))?;
    let result = (|| {
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let exception = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: tid,
            ExceptionPointers: info as *mut _,
            ClientPointers: true.into(),
        };
        // SAFETY: `process` is open with the rights the call reads with, `file` is open for
        // writing for the duration of the call, and `ClientPointers` tells it that `info` is an
        // address in `process`.
        unsafe {
            MiniDumpWriteDump(
                process,
                pid,
                HANDLE(file.as_raw_handle()),
                MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules,
                Some(&exception),
                None,
                None,
            )
        }
        .map_err(|e| format!("writing the dump of process {pid}: {e}"))
    })();
    // SAFETY: `process` was opened above and is not used after this.
    let _ = unsafe { CloseHandle(process) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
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
        write_first_chance_line(&mut line, 0xC000_0005, 0x7ff6_1234_5678, 42).unwrap();
        assert_eq!(
            std::str::from_utf8(line.as_bytes()).unwrap(),
            "\n*** first-chance exception 0xC0000005 at 0x7ff612345678 (tid 42)\n"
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
    /// streams; a wrong `MINIDUMP_EXCEPTION_INFORMATION`, dump type or helper request fails here
    /// instead of at the next real crash. It takes the filter's path, so the dump is written by
    /// the helper process while the other tests keep running here (#3136).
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

        let path = write_minidump_out_of_process(dir.path(), &pointers).unwrap();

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
        // MINIDUMP_EXCEPTION_STREAM: ThreadId, alignment, then ExceptionCode. The thread id
        // came through the helper's request, so a mixed-up request shows here.
        // SAFETY: no preconditions.
        assert_eq!(u32_at(exception), unsafe { GetCurrentThreadId() });
        assert_eq!(u32_at(exception + 8), 0xE000_3087);
        assert!(
            streams
                .iter()
                .any(|(kind, _)| *kind == THREAD_INFO_LIST_STREAM),
            "no thread-info stream: {streams:?}"
        );
        // MINIDUMP_HEADER.Flags is the dump type. The unloaded-module stream is written only
        // when a module has been unloaded, so the type is what shows it was asked for.
        let flags = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
        let wanted = (MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules).0 as u64;
        assert_eq!(flags & wanted, wanted, "dump type {flags:#x}");
    }

    /// Writing a minidump of one's own process can hang the whole process (#3136); the one
    /// writer refuses to, before it creates the file.
    #[test]
    fn the_dump_helper_refuses_its_own_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("self.dmp");
        // SAFETY: no preconditions.
        let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };

        let error = dump_process(pid, tid, 0, &path).unwrap_err();

        assert!(error.contains("this process"), "unexpected error {error:?}");
        assert!(!path.exists(), "the dump file was created");
    }

    /// A helper that fails reports why, without the caller waiting out the deadline. PID 3
    /// never exists (process ids are multiples of 4), so `OpenProcess` fails in the helper.
    #[test]
    fn a_failing_helper_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let started = std::time::Instant::now();

        let error = run_helper(
            &exe,
            &format!("3;0;0;{}", dir.path().join("x.dmp").display()),
        )
        .unwrap_err();

        assert!(
            error.contains("cannot open process 3"),
            "unexpected error {error:?}"
        );
        assert!(
            started.elapsed()
                < std::time::Duration::from_millis(u64::from(DUMP_HELPER_DEADLINE_MS)),
            "the failure was reported only at the deadline"
        );
    }

    /// `MiniDumpWriteDump` is called in one place, `dump_process`, which refuses its own
    /// process. A second call, in a test or anywhere else in `src` or `tests`, fails here: written
    /// in-process while other threads run, it can hang `cargo test` for good (#3136).
    #[test]
    fn minidump_is_written_by_one_function_only() {
        fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        // Split so that this line is not a call site itself.
        let call = concat!("MiniDumpWriteDump", "(");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&root.join("src"), &mut files);
        rust_files(&root.join("tests"), &mut files);
        assert!(
            files
                .iter()
                .any(|f| f.ends_with("src/tests/crash_report.rs")),
            "the scan did not reach this file: {} files",
            files.len()
        );

        let mut sites = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
            for (at, _) in text.match_indices(call) {
                sites.push((file.clone(), text.clone(), at));
            }
        }
        assert_eq!(
            sites.len(),
            1,
            "expected one call site, in `dump_process`; found: {:?}",
            sites.iter().map(|(f, _, at)| (f, at)).collect::<Vec<_>>()
        );
        let (file, text, at) = &sites[0];
        let start = text
            .find("\nfn dump_process(")
            .unwrap_or_else(|| panic!("no `fn dump_process` in {}", file.display()));
        let end = start
            + text[start..]
                .find("\n}\n")
                .expect("dump_process has no end");
        assert!(
            (start..end).contains(at),
            "the call in {} is outside `dump_process`",
            file.display()
        );
    }
    /// Set on the child run of `a_run_that_ends_during_a_crash_report_fails`.
    const MARK_CRASH_ENV: &str = "NEXTFILER_TEST_MARK_CRASH";

    /// A crash on a thread a test started, reported while every test finishes, must not leave the
    /// run green. The child run marks a crash as the filter does and then passes, so its `main`
    /// returns 0; the exit hook must turn that into the exception code. A real fault is not used:
    /// it would leave a dump and a Windows Error Reporting entry on every run.
    #[test]
    fn a_run_that_ends_during_a_crash_report_fails() {
        const CODE: u32 = 0xE000_3136;
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "tests::crash_report::tests::child_run_that_marks_a_crash",
                "--test-threads=1",
            ])
            .env(MARK_CRASH_ENV, CODE.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // SAFETY: the handle belongs to `child`, which outlives the wait.
        let waited = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 60_000) };
        if waited != WAIT_OBJECT_0 {
            let _ = child.kill();
            panic!("the child run did not end within 60 s");
        }
        let status = child.wait().unwrap();
        assert_eq!(
            status.code().map(|c| c as u32),
            Some(CODE),
            "the child run ended with {status} instead of the crash code"
        );
    }

    /// Run only by `a_run_that_ends_during_a_crash_report_fails`, in a process of its own; does
    /// nothing in a plain `--ignored` run.
    #[test]
    #[ignore = "run in a child process by a_run_that_ends_during_a_crash_report_fails"]
    fn child_run_that_marks_a_crash() {
        if let Ok(code) = std::env::var(MARK_CRASH_ENV) {
            mark_crashed(code.parse().unwrap());
        }
    }

    /// The thread name is read from the system call's stack buffer: a named thread reports its
    /// name, which is the test name on a libtest thread.
    ///
    /// Fails when: the `UNICODE_STRING` in the buffer is read at the wrong offsets, or the query
    /// class is wrong (the line would then read `?`).
    #[test]
    fn the_current_thread_name_is_read_from_a_stack_buffer() {
        let name = std::thread::Builder::new()
            .name("nf3176-name-probe".to_string())
            .spawn(|| {
                let mut out = String::new();
                CurrentThreadName.write_to(&mut out).unwrap();
                out
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(name, "nf3176-name-probe");
    }

    /// The report runs inside exception handlers, the first-chance one on a thread that may
    /// recover, so it calls nothing that takes the loader lock or allocates its result on the
    /// heap (#3176 review): waiting there for the loader lock could hang a healthy run.
    ///
    /// Fails when: one of these calls comes back into this file.
    #[test]
    fn names_are_resolved_without_the_loader_lock_or_the_heap() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/crash_report.rs");
        let text = std::fs::read_to_string(&file).unwrap();
        // Split so that these lines are not call sites themselves.
        for call in [
            concat!("GetModuleHandleEx", "W("),
            concat!("GetModuleFileName", "W("),
            concat!("GetThreadDescription", "("),
        ] {
            assert!(
                !text.contains(call),
                "{call} is called in {}",
                file.display()
            );
        }
    }

    /// Set on the child run of `a_handled_access_violation_is_reported_first_chance`.
    const BAD_READ_ENV: &str = "NEXTFILER_TEST_BAD_READ";

    /// **An access violation that a frame handles is still reported** (#3176). The crashes of
    /// `fs_invalidation_controller` faulted inside a shell call that caught the fault and ended
    /// the process itself, so the filter never ran and the run left nothing. `IsBadReadPtr`
    /// faults on its own `__try` and returns `TRUE`, the same shape without the crash. It runs in
    /// a child process so that a plain run does not print the line.
    ///
    /// Fails when: the vectored handler is not registered, or does not write the two lines.
    #[test]
    fn a_handled_access_violation_is_reported_first_chance() {
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "tests::crash_report::tests::child_run_that_reads_a_bad_pointer",
                "--test-threads=1",
            ])
            .env(BAD_READ_ENV, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Read stderr on a thread of its own, so that the wait below keeps its deadline even if
        // the child hangs with the pipe open.
        let mut pipe = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
            text
        });
        // SAFETY: the handle belongs to `child`, which outlives the wait.
        let waited = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 60_000) };
        if waited != WAIT_OBJECT_0 {
            let _ = child.kill();
            panic!("the child run did not end within 60 s");
        }
        let status = child.wait().unwrap();
        let stderr = reader.join().unwrap();
        assert!(
            status.success(),
            "the child run failed with {status}: {stderr}"
        );
        let first = stderr
            .lines()
            .position(|l| l.starts_with("*** first-chance exception 0xC0000005 at 0x"))
            .unwrap_or_else(|| panic!("no first-chance line in: {stderr}"));
        let detail = stderr.lines().nth(first + 1).unwrap_or_default();
        assert!(
            detail.starts_with("*** in ") && !detail.contains("(no module)"),
            "the line after the first-chance line does not name a module: {detail:?}"
        );
    }

    /// Run only by `a_handled_access_violation_is_reported_first_chance`, in a process of its
    /// own; does nothing in a plain `--ignored` run.
    #[test]
    #[ignore = "run in a child process by a_handled_access_violation_is_reported_first_chance"]
    fn child_run_that_reads_a_bad_pointer() {
        use windows::Win32::System::Memory::{
            IsBadReadPtr, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc,
            VirtualFree,
        };
        if std::env::var_os(BAD_READ_ENV).is_none() {
            return;
        }
        // SAFETY: a fresh no-access page; `IsBadReadPtr` handles the fault reading it raises,
        // and the page is released afterwards.
        unsafe {
            let page = VirtualAlloc(None, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_NOACCESS);
            assert!(!page.is_null(), "VirtualAlloc failed");
            assert!(
                IsBadReadPtr(Some(page), 1).as_bool(),
                "the page was readable"
            );
            VirtualFree(page, 0, MEM_RELEASE).unwrap();
        }
    }

    /// **An address in an unloaded module is named with its offset** (#3176: the crash was in
    /// `thumbcache.dll` after COM unloaded it, and the report said `(no module)`). A copy of a
    /// system DLL under a name nothing else loads is loaded and freed, so its unload is in the
    /// loader's trace. The trace is read directly: going through `describe_address` would depend
    /// on no other test loading a module into the freed range in between. A module that another
    /// test loads and unloads in that range within these few lines would still be named instead;
    /// that window is accepted.
    ///
    /// Fails when: the trace is not read, an entry's fields are read at the wrong offsets, or the
    /// name keeps its trailing NULs.
    #[test]
    fn an_unloaded_module_is_named_with_its_offset() {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::LoadLibraryW;
        let system = std::env::var_os("SystemRoot").unwrap();
        let source = Path::new(&system).join("System32").join("msimg32.dll");
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: no preconditions.
        let name = format!("nf3176_{}.dll", unsafe { GetCurrentProcessId() });
        let copy = dir.path().join(&name);
        std::fs::copy(&source, &copy).unwrap();
        let wide: Vec<u16> = copy
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: a NUL-terminated path to a copy of a system DLL; freed right after.
        let base = unsafe {
            let module = LoadLibraryW(windows::core::PCWSTR(wide.as_ptr())).unwrap();
            let base = module.0 as usize;
            FreeLibrary(module).unwrap();
            base
        };

        let (unloaded, offset) =
            unloaded_module_at(base + 0x1000).expect("the unload is not in the loader's trace");
        assert_eq!(String::from_utf16_lossy(unloaded.as_slice()), name);
        assert_eq!(offset, 0x1000);
    }
}
