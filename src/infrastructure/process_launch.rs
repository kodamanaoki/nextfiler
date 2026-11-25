//! Common part for launching external processes (extracted from #855 / #877 in #867).
//!
//! There are three routes that "launch a registered app" — the viewer (`V`, #855), the terminal
//! (#877), and user-defined external commands (`Ctrl+U`, #867). All of them follow the same two
//! decisions, so command-line quoting and process creation are consolidated here. Each module
//! holds only "what to launch".
//!
//! # 1. Call `CreateProcessW` directly
//!
//! - **`std::process::Command`**: it makes the child inherit the standard handles, so if NextFiler
//!   is started from a console (`cargo run`, etc.), the child process's input and output flow into
//!   the terminal it was started from (measured with an A/B comparison in #877).
//! - **`ShellExecuteW`**: it may return a value greater than 32 (= success) even when nothing could
//!   be launched, so it is no basis for judging whether the launch succeeded. This is a route that
//!   returns a typo in the registered content to the user, so a failure has to come back as a
//!   failure.
//!
//! `lpApplicationName` is always `None`. Leaving the executable search to the OS resolves both a
//! registration that is only a name on PATH (`notepad.exe`) and an app execution alias (`wt.exe`).
//!
//! However, **launch targets whose name the app hard-codes** (the terminal, Explorer) are resolved
//! to an absolute path by [`resolve_program`] before being put on the command line. A bare name is
//! resolved in a **search order that includes the current directory**, so if an exe of the same
//! name is placed there, a different binary is launched (on the `runas` route, that would give it
//! the UAC consent). An external command registered by the user (#855 / #867) is specified to
//! "launch the string the user wrote as is", so it is not resolved.
//!
//! # 2. Assemble the command line in UTF-16
//!
//! A Windows file name is not necessarily valid UTF-16 (it may contain a lone surrogate). Going
//! through `to_string_lossy()` replaces it with U+FFFD, and a **different path that does not
//! exist** is passed to the launch target (the launch itself succeeds, so it does not even look
//! like a failure). Paths are put directly from `OsStr` into a `Vec<u16>` by [`push_quoted`] /
//! [`to_wide`].

use std::ffi::{OsStr, OsString};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::SearchPathW;
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{Owned, PCWSTR, PWSTR, w};

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// Encloses one argument in Win32 quoting rules and appends it to `out`.
///
/// The result is shaped so that `CommandLineToArgvW` returns it to the original single string. `\`
/// matters **only when followed by `"`**, so only that case is handled:
///
/// - A `\` right before the closing quote would escape the quote, so it is doubled (`C:\` →
///   `"C:\\"`). If neglected, the quote is eaten for a drive root or a path ending in `\`, and a
///   broken path (`C:"`) is passed to the launch target.
/// - A `"` inside the value becomes `\"`, and the `\` run right before it is also doubled (`a\"b` →
///   `"a\\\"b"`). Paths never contain `"`, so this was not handled before, but the user command's
///   `$I` (#1537) passes arbitrary input as one argument, so `a" b` became `"a" b"` and split into
///   the two arguments `a` and `b` (PR #2394 review P2).
///
/// The output for values containing no `"` is the same as before (it does not affect callers that
/// pass paths).
pub fn push_quoted(out: &mut Vec<u16>, value: &OsStr) {
    use std::os::windows::ffi::OsStrExt;

    out.push(QUOTE);
    let mut backslashes = 0usize;
    for unit in value.encode_wide() {
        match unit {
            BACKSLASH => backslashes += 1,
            QUOTE => {
                // Double the run of `\` and also escape the `"` itself.
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
                out.push(QUOTE);
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                out.push(unit);
                backslashes = 0;
            }
        }
    }
    // A `\` that comes right before the closing quote is doubled.
    out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    out.push(QUOTE);
}

/// Converts to a wide string (NUL-terminated). It does not go through `String`, so a file name
/// that is not valid UTF-16 is not lost either.
pub fn to_wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Resolves an executable name (`wt.exe`, etc.) to an absolute path **without looking at the
/// current directory** (#1360). `None` if it is not found.
///
/// # Why not pass the bare name as is
///
/// Both `CreateProcessW` (with `lpApplicationName` as `None`) and `ShellExecuteExW` resolve an
/// executable name that contains no path in a **search order that includes the current directory**.
/// NextFiler's current directory can be a writable location depending on the shortcut's "working
/// folder", so if an exe of the same name is placed there, **a different binary is launched while
/// the user believes it is the intended terminal**. On the `runas` route, that would give the
/// different binary the UAC consent (PR #1629 review finding).
///
/// In a measurement (2026-08-14), for each of `wt.exe` / `pwsh.exe` / `powershell.exe`, **the real
/// one launched** even when an exe of the same name was placed in both the current directory and
/// `lpDirectory` — `pwsh` and `powershell` because the `App Paths` registration takes effect before
/// the file system search, and `wt.exe` because it is an app execution alias. But **this protection
/// is a mechanism that differs by name and by environment, and we cannot control it** (a `pwsh.exe`
/// in a layout without `App Paths` falls to the file system search). Do not rely on unguaranteed
/// behavior in a launch that involves elevation.
///
/// # Where it searches
///
/// Only the system directory → the Windows directory → the **absolute-path entries** of `PATH`.
/// Relative entries (`.`, `bin`, etc.) are dropped because they are resolved against the current
/// directory. The system directory is put first so that `powershell.exe` is settled to the real
/// one in System32 even if `PATH` is polluted.
pub fn resolve_program(program: &str) -> Option<OsString> {
    let search_path = safe_search_path();
    search_program(PCWSTR(search_path.as_ptr()), program, PCWSTR::null())
}

/// Finds `program` in the locations `CreateProcessW` searches when `lpApplicationName` is `None`,
/// adding `.exe` to a name without an extension as it does. A path is looked up as it is.
///
/// **Not for choosing what to launch**: unlike [`resolve_program`], it includes the folder of our
/// executable and the current directory. It answers which program a command line the user
/// registered will launch (#3243).
pub fn find_program_as_create_process(program: &str) -> Option<OsString> {
    // With no path given, `SearchPathW` searches our executable's folder, the current directory,
    // the system directories and `PATH`.
    search_program(PCWSTR::null(), program, w!(".exe"))
}

/// Calls `SearchPathW`. A null `search_path` is the system's own search order.
fn search_program(search_path: PCWSTR, program: &str, extension: PCWSTR) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;

    let file = to_wide(OsStr::new(program));

    let mut buffer = vec![0u16; 512];
    // If the first call is not enough, the required length is returned, so one retry is enough.
    for _ in 0..2 {
        // SAFETY: the inputs are null or NUL-terminated wide strings that live during the call.
        //         `lpbuffer` is the write destination, and the return value tells the actual
        //         length.
        let written = unsafe {
            SearchPathW(
                search_path,
                PCWSTR(file.as_ptr()),
                extension,
                Some(&mut buffer),
                None,
            )
        } as usize;
        if written == 0 {
            return None;
        }
        if written < buffer.len() {
            return Some(OsString::from_wide(&buffer[..written]));
        }
        // The buffer is too small. The return value is the required length including the NUL.
        buffer = vec![0u16; written];
    }
    None
}

/// The directory list that [`resolve_program`] searches (`;`-separated, NUL-terminated).
fn safe_search_path() -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let mut dirs: Vec<OsString> = Vec::new();
    if let Some(dir) = system_directory(GetSystemDirectoryW) {
        dirs.push(dir);
    }
    if let Some(dir) = system_directory(GetWindowsDirectoryW) {
        dirs.push(dir);
    }
    if let Some(path) = std::env::var_os("PATH") {
        // `Path::is_absolute` requires a "prefix + root" on Windows, so `.`, `bin`, and `\dir`
        // (based on the current drive) are all dropped.
        dirs.extend(
            std::env::split_paths(&path)
                .filter(|entry| entry.is_absolute())
                .map(|entry| entry.into_os_string()),
        );
    }

    let mut joined: Vec<u16> = Vec::new();
    for dir in dirs {
        if !joined.is_empty() {
            joined.push(b';' as u16);
        }
        joined.extend(dir.encode_wide());
    }
    joined.push(0);
    joined
}

/// Calls `GetSystemDirectoryW` / `GetWindowsDirectoryW` to get the path.
fn system_directory(get: unsafe fn(Option<&mut [u16]>) -> u32) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;

    let mut buffer = vec![0u16; 512];
    // SAFETY: only a writable buffer is passed. The return value is the actual length (excluding
    // the NUL).
    let written = unsafe { get(Some(&mut buffer)) } as usize;
    if written == 0 || written >= buffer.len() {
        return None;
    }
    Some(OsString::from_wide(&buffer[..written]))
}

/// Launches a process with the NUL-terminated `command_line` and returns without waiting.
///
/// `working_dir` is a NUL-terminated wide string (`None` means the same working directory as
/// NextFiler). `flags` is the per-route difference, and only the terminal (#877), which launches a
/// console app, passes `CREATE_NEW_CONSOLE` — attached to a route that assumes a GUI app, an empty
/// console window would appear on every launch.
///
/// Handles are not inherited (`bInheritHandles = false`). The launched app lives until the user
/// closes it, so we do not wait for it to exit and close only the handles we hold (if not closed,
/// the process object is not released even after the process exits).
pub fn spawn_detached(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<()> {
    // The received process handle is not used, so it is closed here (the `Owned` Drop).
    create_process(command_line, working_dir, flags).map(drop)
}

/// The same launch as [`spawn_detached`], but **hands the process handle to the caller** (#1458).
///
/// It is used to wait for an external editor to exit (to close the editing session). `hThread` is
/// closed here and only `hProcess` is returned as an [`Owned`] — if it is dropped, Drop calls
/// `CloseHandle`, so nothing leaks even on a route that does not wait. The argument conventions
/// (NUL-terminated, not inherited) are the same as [`spawn_detached`].
pub fn spawn_tracked(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<Owned<HANDLE>> {
    create_process(command_line, working_dir, flags)
}

/// A single `CreateProcessW` call (the common part of [`spawn_detached`] / [`spawn_tracked`]).
/// `hThread` is closed and `hProcess` is returned as an owned handle.
fn create_process(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<Owned<HANDLE>> {
    debug_assert_eq!(
        command_line.last(),
        Some(&0),
        "the command line is NUL-terminated"
    );
    debug_assert!(
        working_dir.is_none_or(|dir| dir.last() == Some(&0)),
        "the working directory is NUL-terminated"
    );

    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: both wide strings are NUL-terminated and live during the call (`CreateProcessW` may
    //         rewrite the command-line buffer, so it is passed mutably).
    //         `lpApplicationName` is `None` (PATH resolution is left to the OS).
    unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            working_dir.map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
            &startup_info,
            &mut process_info,
        )?;
    }

    // SAFETY: two valid handles, not yet closed, returned only on success. The thread is not used,
    //         so it is closed, and ownership of the process is held by the returned `Owned`.
    unsafe {
        let _ = CloseHandle(process_info.hThread);
        Ok(Owned::new(process_info.hProcess))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn quoted(path: &str) -> String {
        let mut out = Vec::new();
        push_quoted(&mut out, Path::new(path).as_os_str());
        String::from_utf16(&out).expect("valid UTF-16")
    }

    /// A value enclosed by `push_quoted` returns to **the original single string** through
    /// `CommandLineToArgvW` (PR #2394 review P2).
    ///
    /// Rather than lining up the expected spellings by hand, it passes the value through the parser
    /// that the launch target actually uses and checks the round trip. A table of spellings cannot
    /// catch "we got the expected value wrong along with the code". The argument in the
    /// executable's role is placed first because `CommandLineToArgvW` reads only the first argument
    /// under a different rule (it does not interpret `\`).
    #[test]
    fn quoted_values_round_trip_through_command_line_to_argv() {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;

        for value in [
            "plain",
            "with space",
            r"C:\",
            r"C:\dir\",
            r"C:\Program Files\x",
            r#"a" b"#,
            r#""quoted""#,
            r#"a\"b"#,
            r#"a\\"b"#,
            r#"end\\"#,
            r#"x\" y\"#,
            "",
        ] {
            let mut line: Vec<u16> = "tool.exe ".encode_utf16().collect();
            push_quoted(&mut line, OsStr::new(value));
            line.push(0);

            let mut argc = 0;
            let argv = unsafe { CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut argc) };
            assert!(!argv.is_null(), "failed to parse {value:?}");
            let args: Vec<String> = (0..argc as usize)
                .map(|i| unsafe { (*argv.add(i)).to_string() }.expect("valid UTF-16"))
                .collect();
            unsafe {
                let _ = LocalFree(Some(HLOCAL(argv.cast())));
            }

            assert_eq!(
                args,
                vec!["tool.exe".to_string(), value.to_string()],
                "{value:?} should come back as one argument (assembled: {})",
                String::from_utf16_lossy(&line[..line.len() - 1])
            );
        }
    }

    /// The spelling of values (paths) containing no `"` is as before (it does not change even
    /// though PR #2394 widened the quoting rules).
    #[test]
    fn values_without_quotes_keep_their_spelling() {
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\a b\c"), r#""C:\a b\c""#);
        assert_eq!(quoted(r"\\server\share\"), r#""\\server\share\\""#);
    }

    /// Does **not bring the current directory into** [`safe_search_path`] (#1360 / PR #1629).
    ///
    /// If `PATH` has relative entries mixed in (`.`, `bin`, `\tools` based on the current drive),
    /// `SearchPathW` resolves them against the current directory — and the point of no longer
    /// passing a bare name disappears there. `PATH` is swapped in and measured so that the decision
    /// is made **without depending on the contents of the environment variable**.
    #[test]
    fn the_search_path_drops_relative_entries() {
        // To avoid fighting other tests over `PATH`, swap it only in this one place and restore it.
        let saved = std::env::var_os("PATH");
        // SAFETY: a swap inside one test that runs on a single thread, and it is always restored at
        // the end.
        unsafe {
            std::env::set_var("PATH", r".;bin;\tools;C:\abs\one;;D:\abs\two");
        }
        let joined = String::from_utf16(&safe_search_path()).expect("valid UTF-16");
        unsafe {
            match saved {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
        }

        let entries: Vec<&str> = joined.trim_end_matches('\0').split(';').collect();
        assert!(
            entries.contains(&r"C:\abs\one") && entries.contains(&r"D:\abs\two"),
            "absolute-path entries were dropped: {entries:?}"
        );
        for dropped in [".", "bin", r"\tools", ""] {
            assert!(
                !entries.contains(&dropped),
                "the relative entry `{dropped}` remains: {entries:?}"
            );
        }
        // The system directory is put first (even if `PATH` is polluted, it is settled to the real
        // one in System32).
        assert!(
            entries[0].to_ascii_lowercase().ends_with("system32"),
            "the first entry is not the system directory: {entries:?}"
        );
    }

    /// It resolves in the real environment, and settles to **a real entity at an absolute path**.
    ///
    /// `cmd.exe` is in System32 and is always present on every Windows.
    #[test]
    fn resolve_program_returns_an_absolute_existing_path() {
        let resolved = resolve_program("cmd.exe").expect("cmd.exe can always be resolved");
        let path = Path::new(&resolved);
        assert!(
            path.is_absolute(),
            "not an absolute path: {}",
            path.display()
        );
        assert!(path.is_file(), "not a real entity: {}", path.display());
    }

    /// A name that exists nowhere is `None` (the caller moves on to the next one, treating it as
    /// "that candidate is not there").
    #[test]
    fn resolve_program_reports_missing_programs() {
        assert!(resolve_program("nextfiler-no-such-program.exe").is_none());
    }

    /// A trailing `\` is doubled to protect the closing quote. With `"C:\"` as is,
    /// `CommandLineToArgvW` regards the quote as already escaped, and `C:"` is passed to the launch
    /// target.
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\dir\"), r#""C:\dir\\""#);
        // A `\` in the middle is left as is.
        assert_eq!(quoted(r"C:\dir\a.txt"), r#""C:\dir\a.txt""#);
        // The leading `\\` of a UNC path is not right before the closing quote, so it is not
        // doubled (doubling it would make a different path).
        assert_eq!(quoted(r"\\server\share\a.txt"), r#""\\server\share\a.txt""#);
    }

    /// A file name that is not valid UTF-16 (a lone surrogate) is not lost either.
    ///
    /// Going through `to_string_lossy()` replaces the surrogate with U+FFFD, and a **different file
    /// that does not exist** is passed to the launch target (the launch happens, so it does not
    /// even look like a failure).
    #[test]
    fn lone_surrogates_survive_quoting_and_conversion() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let path = OsString::from_wide(&raw);

        let mut quoted = Vec::new();
        push_quoted(&mut quoted, &path);
        let mut expected = vec![QUOTE];
        expected.extend_from_slice(&raw);
        expected.push(QUOTE);
        assert_eq!(quoted, expected);
        assert!(
            !quoted.contains(&0xFFFD),
            "the replacement character must not be mixed in"
        );

        let wide = to_wide(&path);
        assert_eq!(wide.last(), Some(&0), "must be NUL-terminated");
        assert_eq!(&wide[..wide.len() - 1], raw.as_slice());
    }
}
