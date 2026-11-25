//! Launches a terminal with the current folder as its working directory (#877).
//!
//! The launch targets are, in priority order, Windows Terminal → PowerShell 7 (`pwsh`) → Windows
//! PowerShell (`powershell`). Whether one is not installed is decided by **the failure of the
//! launch** (`wt.exe` remains on PATH as an app execution alias in
//! `%LOCALAPPDATA%\Microsoft\WindowsApps`, so deciding by the existence of the file would give a
//! false detection in an environment where it is not installed).
//!
//! # Following the OS's "default terminal application" (#1503)
//!
//! On Windows 11, when a console app creates a new console, the OS swaps in the host (**console
//! handoff**). So if `pwsh` / `powershell` is started with `CREATE_NEW_CONSOLE`, the host becomes
//! the default terminal the user set — whether conhost or a third-party terminal that supports the
//! handoff. #1503 was that **placing `wt.exe` first bypassed this mechanism**.
//!
//! However, simply removing `wt.exe` causes two regressions. `wt.exe` opens with Windows Terminal's
//! **default profile**, whereas with the handoff the `pwsh` that was passed is loaded as is; and
//! Windows 10 has no handoff mechanism, so Windows Terminal users would always get conhost. So
//! [`prefers_windows_terminal`] decides only "whether `wt.exe` may be tried", and skips this
//! candidate when the default is explicitly something other than Windows Terminal.
//!
//! The launch calls [`CreateProcessW`] directly. Two means that could be written more briefly were
//! confirmed on a real machine and then rejected:
//!
//! - **`std::process::Command`**: it makes the child inherit the standard handles (it sets
//!   `STARTF_USESTDHANDLES` when inheriting), so if NextFiler is started from a console
//!   (`cargo run`, etc.), **the input and output of the opened shell flow into the terminal it was
//!   started from**. In an A/B under the same conditions, we confirmed that with the `Command`
//!   version the child shell's prompt appears in the launching console, and that it does not appear
//!   with this implementation using `bInheritHandles = FALSE`. Conversely, on a GUI launch (no
//!   console), a shell that grabbed the inherited invalid handles cannot use the new console opened
//!   with `CREATE_NEW_CONSOLE`.
//! - **`ShellExecuteW`** (the same approach as `external_open.rs`): it may return a value greater
//!   than 32 (= success) even when nothing could be launched (measured), so it **is no basis for
//!   judging the fallback**.
//!
//! Note that the `lpApplicationName` passed to `CreateProcessW` is `None`. By leaving the
//! executable search to the OS, `wt.exe`'s app execution alias (a 0-byte reparse point) is also
//! resolved.
//!
//! The working directory is passed with the `-d` argument only to `wt.exe`, because `wt.exe` is not
//! the terminal itself but a **launcher**, and it does not inherit `lpCurrentDirectory` and opens
//! at the default profile's starting directory. `pwsh` / `powershell` use `lpCurrentDirectory` as
//! the working directory as is. That argument has its `;` escaped ([`escape_wt_delimiters`],
//! #3215): `wt.exe` splits at `;` even inside quotes, so a folder name could otherwise run a
//! command.
//!
//! # Opening as administrator (#1360)
//!
//! Only elevation cannot be raised by `CreateProcessW` (elevation is mediated by the AppInfo
//! service, so it has to go through the shell's `runas` verb). So only [`open_admin_terminal_at`]
//! uses `ShellExecuteExW`. The candidate table and [`prefers_windows_terminal`] are shared with the
//! normal version.
//!
//! The crux of this route is **the condition for cutting off the fallback**, and the classification
//! of failures is consolidated in [`classify_failure`]. Moving on to the next candidate for
//! anything other than "not there" would show the UAC consent dialog as many times in a row as
//! there are candidates.
//!
//! Two points confirmed on a real machine (2026-08-14):
//!
//! - **`wt.exe`'s app execution alias is also resolved with `runas`** (an elevated Windows Terminal
//!   opened, and `OpenProcess` was refused from a non-elevated process). The working directory also
//!   arrived (after NextFiler was shut down, only the target folder could not be deleted, while the
//!   control folder could be removed).
//! - **If an already elevated Windows Terminal is running, the second launch loads into it without
//!   asking for consent.** This is because `wt.exe` hands off to the existing elevated instance,
//!   and it has nothing to do with the branching here. When verifying cancellation, unless you
//!   first check that no elevated WT is present, you get a **green that did not actually measure**.

use crate::domain::error::AppError;
use crate::infrastructure::elevation_trust;
use crate::infrastructure::local_filesystem::win32_error_codes::win32_code;
use crate::infrastructure::process_launch::{
    find_program_as_create_process, push_quoted, resolve_program, spawn_detached, to_wide,
};
use crate::infrastructure::registry::RegKey;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_NO_ASSOCIATION, ERROR_PATH_NOT_FOUND,
};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

/// The executable name of Windows Terminal. The same spelling is used in the candidate table and in
/// the specification of "the candidate to skip".
const WINDOWS_TERMINAL: &str = "wt.exe";

/// One candidate terminal to try to launch.
pub struct TerminalCandidate {
    /// The executable name. Path resolution is left to `CreateProcessW` (app execution aliases are
    /// also resolved).
    pub program: &'static str,
    /// Whether the working directory also needs to be passed as an argument (`-d <dir>`) (Windows
    /// Terminal only).
    pub dir_as_arg: bool,
}

/// The order in which launches are tried. It tries them from the front and uses the first that
/// succeeds.
pub const CANDIDATES: &[TerminalCandidate] = &[
    TerminalCandidate {
        program: WINDOWS_TERMINAL,
        dir_as_arg: true,
    },
    TerminalCandidate {
        program: "pwsh.exe",
        dir_as_arg: false,
    },
    TerminalCandidate {
        program: "powershell.exe",
        dir_as_arg: false,
    },
];

/// The key (under `HKEY_CURRENT_USER`) where the "default terminal application" setting is stored.
///
/// `%%` is part of the key name (not an environment-variable expansion). Windows Terminal's
/// `AppxManifest.xml` lists this key in `virtualization:ExcludedKey`, which confirms that **this is
/// where the setting really lives**, not in a per-package virtual registry.
const DELEGATION_KEY: &str = r"Console\%%Startup";

/// The name of the value that points to the terminal-side handoff target. It is written as a pair
/// with the console-side `DelegationConsole`, but what we want to see here is "which terminal gets
/// loaded", so only the terminal side is read.
const DELEGATION_TERMINAL: &str = "DelegationTerminal";

/// The value meaning "Let Windows decide" = **no terminal was chosen** (measured on 2026-08-13 by
/// reading the registry while switching the settings UI). The same measurement shows that "Windows
/// Console Host" is a different CLSID, `{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}` — **reading the
/// zero GUID as the console host would drag in even environments where the setting was never
/// touched.**
const NO_EXPLICIT_CHOICE: &str = "00000000-0000-0000-0000-000000000000";

/// If this value is set, `wt.exe` may be launched directly.
///
/// The presence of braces and letter case do not matter (normalized in
/// [`prefers_windows_terminal`]).
const WINDOWS_TERMINAL_ALLOWED: &[&str] = &[
    // The terminal-side CLSID that Windows Terminal (stable) registers through the
    // `com.microsoft.windows.console.host` extension (measured from `AppxManifest.xml`).
    "E12CFF52-A866-4C77-9A90-F570A7AA2C6B",
    NO_EXPLICIT_CHOICE,
];

/// Reads `HKCU\Console\%%Startup\DelegationTerminal`. `None` if unset.
///
/// It is also `None` in an environment where the key itself is absent (Windows 10, which has no
/// handoff mechanism, etc.).
fn delegation_terminal() -> Option<String> {
    RegKey::open(HKEY_CURRENT_USER, DELEGATION_KEY)?.read_string(DELEGATION_TERMINAL)
}

/// Decides from the setting value "whether `wt.exe` may be included among the candidates".
///
/// All it looks at is whether the user **explicitly** chose a different terminal.
///
/// - `None` (neither value nor key exists = Windows 10, which has no handoff mechanism, etc.):
///   **include**.
/// - [`NO_EXPLICIT_CHOICE`] ("Let Windows decide"): **include**. If even the state where no
///   terminal was chosen were left to the OS's judgment, **the behavior of environments where the
///   setting was not touched would change** (on this development machine the handoff target was
///   measured to be conhost). What #1503 wants to fix is "I changed it but it is not reflected",
///   not changing the default of people who did not touch it.
/// - Windows Terminal's CLSID: include. Via `wt.exe` it opens with the default profile.
/// - Anything else (console host chosen explicitly, a third-party terminal): **do not include**.
///   `pwsh` / `powershell` is started in a new console, and the choice of host is left to the OS's
///   handoff.
fn prefers_windows_terminal(delegation_terminal: Option<&str>) -> bool {
    let Some(value) = delegation_terminal else {
        return true;
    };
    let id = value
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    WINDOWS_TERMINAL_ALLOWED
        .iter()
        .any(|allowed| id.eq_ignore_ascii_case(allowed))
}

/// The candidate sequence actually tried. If `prefers_wt` is false, Windows Terminal is skipped.
///
/// It is excluded by name, not by position. Even if the order of the candidate table changes, the
/// intent does not drift.
fn candidates_for(prefers_wt: bool) -> impl Iterator<Item = &'static TerminalCandidate> {
    CANDIDATES
        .iter()
        .filter(move |candidate| prefers_wt || candidate.program != WINDOWS_TERMINAL)
}

/// The command line (NUL-terminated) for launching the resolved `program` (an absolute path) in
/// `dir`.
///
/// The paths are assembled **in UTF-16** without going through `String` (the reason is in
/// [`process_launch`](crate::infrastructure::process_launch)).
///
/// **The executable's path is also quoted.** The resolved location can contain whitespace
/// (`C:\Program Files\PowerShell\7\pwsh.exe`), and placed bare it would try to launch
/// `C:\Program`.
fn command_line_for(program: &OsStr, candidate: &TerminalCandidate, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = Vec::new();
    push_quoted(&mut command_line, program);
    if candidate.dir_as_arg {
        command_line.extend(" -d ".encode_utf16());
        push_quoted(&mut command_line, &escape_wt_delimiters(dir.as_os_str()));
    }
    command_line.push(0);
    command_line
}

/// Escapes every `;` in a value passed to `wt.exe` as `\;` (#3215).
///
/// `wt.exe` splits its own arguments into subcommands at `;` **even inside a quoted argument** —
/// the quotes are gone by the time it looks (`CommandLineToArgvW` has removed them). Measured on
/// Windows Terminal 1.25 (2026-11-23): `wt.exe -d "C:\tmp\x;notepad"` opened a second tab whose
/// command line was `notepad`, and Notepad started. A folder name from an archive or a share
/// could therefore run a command of its author's choice.
///
/// `\;` is the escape `wt.exe` documents, and it turns `\;` back into `;` and nothing else. Every
/// `;` gets one, whatever precedes it, which the same measurement confirmed:
///
/// - `y;z` / `b;` / `a;;b` each opened one tab in that folder (a trailing `\;` before the closing
///   quote is not a `\"`, so the quoting rules of [`push_quoted`] are unaffected);
/// - a folder named `;b` directly under a separator is sent as `…\\;b`, which `wt.exe` reads as
///   `…\;b`. Sending it unescaped (`…\;b`) **lost the separator** and the tab did not open there.
///
/// Built in UTF-16 so that a name that is not valid UTF-16 survives (the reason is in
/// [`process_launch`](crate::infrastructure::process_launch)). Only `wt.exe` reads `;` this way,
/// so only a value that reaches it goes through here: our own `-d` value, and the values inserted
/// into a command line the user registered, when [`launches_windows_terminal`] (#3243).
pub fn escape_wt_delimiters(value: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    const BACKSLASH: u16 = b'\\' as u16;
    const SEMICOLON: u16 = b';' as u16;
    let mut escaped: Vec<u16> = Vec::new();
    for unit in value.encode_wide() {
        if unit == SEMICOLON {
            escaped.push(BACKSLASH);
        }
        escaped.push(unit);
    }
    OsString::from_wide(&escaped)
}

/// Whether a command line starting with `head` launches Windows Terminal (`wt` / `wt.exe`, #3243).
///
/// `head` is the part the user registered (the executable, possibly with arguments), as it is
/// passed to `CreateProcessW` with `lpApplicationName` as `None`. The executable is read the way
/// `CreateProcessW` documents:
///
/// - if it starts with `"`, up to the closing quote;
/// - otherwise up to whitespace, extended word by word (`C:\Program Files\WT\wt.exe -d`): the first
///   candidate that exists is launched (`C:\app\viewer.exe ..\wt` is the viewer). If none exists,
///   nothing launches, and a candidate named `wt` is taken as it is.
///
/// The disk is looked at only when an unquoted command line of several words has a candidate named
/// `wt` that is not just the bare first word, so an ordinary registration costs nothing.
///
/// The decision is by file name alone, whatever the folder and the letter case. An indirect launch
/// (`cmd /c wt …`) is out of scope: the program that receives the value there is `cmd`, which has
/// metacharacters of its own.
pub fn launches_windows_terminal(head: &[u16]) -> bool {
    launches_windows_terminal_with(head, &program_exists)
}

fn launches_windows_terminal_with(head: &[u16], exists: &dyn Fn(&str) -> bool) -> bool {
    let head = String::from_utf16_lossy(head);
    let head = head.trim();
    if let Some(quoted) = head.strip_prefix('"') {
        return is_wt_name(quoted.split('"').next().unwrap_or_default());
    }

    // A quote cannot be part of a path, so the executable ends before it.
    let head = head.split('"').next().unwrap_or_default();
    let candidates: Vec<&str> = head
        .match_indices([' ', '\t'])
        .map(|(index, _)| index)
        .chain(std::iter::once(head.len()))
        .map(|end| &head[..end])
        .collect();
    if !candidates.iter().any(|candidate| is_wt_name(candidate)) {
        return false;
    }
    let bare_first = !candidates[0].contains(['\\', '/', ':']);
    if candidates.len() == 1 || (bare_first && is_wt_name(candidates[0])) {
        return true;
    }
    candidates
        .iter()
        .find(|candidate| exists(candidate))
        .is_none_or(|candidate| is_wt_name(candidate))
}

/// Whether `CreateProcessW` would find `candidate` as the executable.
fn program_exists(candidate: &str) -> bool {
    find_program_as_create_process(candidate.trim_end()).is_some_and(|found| {
        // Not followed: an app execution alias is a reparse point that does not open as a file.
        Path::new(&found)
            .symlink_metadata()
            .is_ok_and(|metadata| !metadata.is_dir())
    })
}

/// Whether the file name of `path` is `wt` or `wt.exe`. Trailing dots and spaces are dropped, as
/// Win32 path normalization does.
fn is_wt_name(path: &str) -> bool {
    let name = path.rsplit(['\\', '/', ':']).next().unwrap_or_default();
    let name = name.trim_end_matches(['.', ' ']);
    name.eq_ignore_ascii_case("wt") || name.eq_ignore_ascii_case(WINDOWS_TERMINAL)
}

/// Opens a terminal with `dir` as the working directory.
///
/// It tries the candidates in order, and if none can be launched it returns
/// [`AppError::ExternalOpenFailed`]. The caller must not stay unresponsive and should notify with a
/// toast.
pub fn open_terminal_at(dir: &Path) -> Result<(), AppError> {
    let setting = delegation_terminal();
    let prefers_wt = prefers_windows_terminal(setting.as_deref());
    // An observation point on a real machine. Which way it fell cannot be traced from the launched
    // process (the host after the handoff is indistinguishable from those of other sessions), so
    // the inputs to the decision and the decision are left here.
    log::info!(
        "open_terminal_at: default terminal={} → {} will be {}",
        setting.as_deref().unwrap_or("(unset)"),
        WINDOWS_TERMINAL,
        if prefers_wt { "tried" } else { "skipped" }
    );

    for candidate in candidates_for(prefers_wt) {
        match launch(candidate, dir) {
            Ok(()) => {
                log::info!(
                    "open_terminal_at: launched {} ({})",
                    candidate.program,
                    dir.display()
                );
                return Ok(());
            }
            Err(error) => {
                log::debug!(
                    "open_terminal_at: failed to launch {} ({error})",
                    candidate.program
                );
            }
        }
    }

    // The notification is merged into "failure to launch an external app" (`error-external-open`).
    // The wording is "Check that the corresponding app is installed.", so what is inserted is not
    // the executable name but a product name the user can look for. **Products that were not tried
    // are not named** — making the user look for Windows Terminal when the default was the console
    // host and `wt.exe` was skipped would be misleading guidance.
    log::warn!("open_terminal_at: no terminal can be launched");
    Err(AppError::ExternalOpenFailed(
        failure_message(prefers_wt).to_string(),
    ))
}

/// The product name inserted into the toast when no candidate could be launched. Only the
/// candidates that were tried are named.
fn failure_message(prefers_wt: bool) -> &'static str {
    if prefers_wt {
        "Windows Terminal / PowerShell"
    } else {
        "PowerShell"
    }
}

/// Launches one candidate. If it is not installed, either resolution fails or `CreateProcessW`
/// fails.
///
/// The executable is passed after being resolved to an absolute path by [`resolve_program`]
/// **without looking at the current directory** (the reason is in
/// [`process_launch`](crate::infrastructure::process_launch)). Being unable to resolve it = that
/// candidate is not there, so the caller may move on to the next candidate.
///
/// `CREATE_NEW_CONSOLE` is attached only on this route. What is opened is a console app, so without
/// it the app would grab NextFiler's own console (if any).
fn launch(candidate: &TerminalCandidate, dir: &Path) -> windows::core::Result<()> {
    let Some(program) = resolve_program(candidate.program) else {
        return Err(windows::core::Error::from_hresult(
            windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0),
        ));
    };
    let mut command_line = command_line_for(&program, candidate, dir);
    let directory = to_wide(dir.as_os_str());
    spawn_detached(&mut command_line, Some(&directory), CREATE_NEW_CONSOLE)
}

// ===== Opening as administrator (#1360) =====
//
// Only elevation cannot be raised by [`CreateProcessW`] (elevation is mediated by the AppInfo
// service, so it has to go through the shell's `runas` verb). That is why **only this route** uses
// `ShellExecuteExW`. The candidate table and [`prefers_windows_terminal`] are shared with the
// normal version — if they were separated, #1503's "following the default terminal application"
// would silently break on the administrator side alone.

/// The result of launching an elevated terminal (#1360).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalLaunch {
    /// Launched.
    Started,
    /// "No" was chosen in the UAC consent dialog. This is **not a failure**, so the caller shows no
    /// notification (Explorer does the same).
    Cancelled,
}

/// The result of trying one candidate for an elevated launch. **Whether the fallback may continue**
/// is decided here.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attempt {
    /// Launched.
    Started,
    /// That candidate is not there (not installed). The next candidate may be tried.
    Missing,
    /// It is there, but its real entity **can be replaced by a non-administrator** (#1360 /
    /// PR #1629). It is not used for elevation and the next candidate is tried. UAC has not been
    /// shown, so continuing does not add consent dialogs.
    Untrusted,
    /// The user refused at UAC. Cut off (and show no notification).
    Cancelled,
    /// Any other failure. Cut off and notify the reason.
    Failed(String),
}

/// Maps a `ShellExecuteExW` failure to an [`Attempt`]. `win32_code` is a value equivalent to
/// `GetLastError`, and
/// [`win32_code`](crate::infrastructure::local_filesystem::win32_error_codes::win32_code) is the
/// only entry for extracting it (comparing an HRESULT as is kills the whole branch; #1673).
///
/// The design of this function is that **only the known "not there" moves on to the next**, and
/// unknown failures fall to the cut-off side. The breakage most to be avoided in the `runas`
/// fallback is "the UAC consent dialog appears as many times in a row as there are candidates", and
/// letting an unknown failure pass through falls into it. The loss when it falls the other way is
/// only "not trying a candidate that might have been elevatable", and not-installed is moreover
/// stated explicitly here as [`ERROR_FILE_NOT_FOUND`].
///
/// The values measured on a real machine on 2026-08-14 (calling `ShellExecuteExW` + `runas`
/// directly):
///
/// - A nonexistent executable → both `GetLastError` / `hInstApp` are **2**
///   ([`ERROR_FILE_NOT_FOUND`]). **No consent dialog appears** (the existence check finishes first)
///   = moving on from "not there" to the next does not add UAC prompts.
/// - "No" at UAC → **1223** ([`ERROR_CANCELLED`]). That cutting off here keeps a second consent
///   dialog from appearing was confirmed by the fact that `pwsh` / `powershell` are not tried after
///   a refusal.
fn classify_failure(win32_code: Option<u32>, message: String) -> Attempt {
    const MISSING: &[u32] = &[
        ERROR_FILE_NOT_FOUND.0,
        ERROR_PATH_NOT_FOUND.0,
        ERROR_NO_ASSOCIATION.0,
    ];
    // A failure not in the `HRESULT_FROM_WIN32` form (from COM) has no Win32 code = it matches no
    // classification and falls to [`Attempt::Failed`]. This used to be represented by 0 here, but 0
    // is also `ERROR_SUCCESS`, so "no code" and "success" were the same value.
    let Some(win32_code) = win32_code else {
        return Attempt::Failed(message);
    };
    if MISSING.contains(&win32_code) {
        Attempt::Missing
    } else if win32_code == ERROR_CANCELLED.0 {
        Attempt::Cancelled
    } else {
        Attempt::Failed(message)
    }
}

/// The core that tries the candidates in order. `attempt` can be swapped out, so the cut-off rules
/// can be verified without a real UAC (UAC cannot be clicked from a test).
fn run_elevated_chain(
    prefers_wt: bool,
    mut attempt: impl FnMut(&TerminalCandidate) -> Attempt,
) -> Result<TerminalLaunch, AppError> {
    // Whether it was "not there" or "not used because it is untrusted" changes the guidance when
    // the candidates run out.
    let mut skipped_untrusted = false;
    for candidate in candidates_for(prefers_wt) {
        match attempt(candidate) {
            Attempt::Started => {
                log::info!("open_admin_terminal_at: launched {}", candidate.program);
                return Ok(TerminalLaunch::Started);
            }
            Attempt::Missing => {
                log::debug!("open_admin_terminal_at: {} not found", candidate.program);
            }
            Attempt::Untrusted => {
                // An observation point on a real machine. "Why did PowerShell open instead of WT"
                // can be told from here alone.
                log::warn!(
                    "open_admin_terminal_at: {} is replaceable by a non-admin, not used to elevate",
                    candidate.program
                );
                skipped_untrusted = true;
            }
            Attempt::Cancelled => {
                log::info!(
                    "open_admin_terminal_at: the user refused elevation of {}",
                    candidate.program
                );
                return Ok(TerminalLaunch::Cancelled);
            }
            Attempt::Failed(message) => {
                log::warn!(
                    "open_admin_terminal_at: elevation of {} failed ({message})",
                    candidate.program
                );
                return Err(AppError::ElevationFailed(message));
            }
        }
    }

    // If there was a candidate skipped as untrusted, "check the installation" is misleading
    // guidance. The real entity was there but was not used, so say so (#1360 / PR #1629).
    if skipped_untrusted {
        log::warn!("open_admin_terminal_at: no candidate with a trusted real entity");
        return Err(AppError::ElevationUntrusted);
    }

    // Only when all candidates run out as "not there" does it merge into the same "check the
    // installation" as the normal version (this wording is correct only in this branch).
    log::warn!("open_admin_terminal_at: no terminal can be launched");
    Err(AppError::ExternalOpenFailed(
        failure_message(prefers_wt).to_string(),
    ))
}

/// Opens a terminal as administrator with `dir` as the working directory (#1360).
///
/// The OS shows the UAC consent dialog. If consent is not given, it returns
/// [`TerminalLaunch::Cancelled`] and **does not move on to the next candidate** (moving on would
/// show the consent dialog as many times as there are candidates).
pub fn open_admin_terminal_at(dir: &Path) -> Result<TerminalLaunch, AppError> {
    let setting = delegation_terminal();
    let prefers_wt = prefers_windows_terminal(setting.as_deref());
    // An observation point on a real machine (the same form as #1494 / #1503). A process after
    // elevation differs only in its owner and is hard to tell apart, so the inputs to the decision
    // and the decision are left here.
    log::info!(
        "open_admin_terminal_at: default terminal={} → {} will be {}",
        setting.as_deref().unwrap_or("(unset)"),
        WINDOWS_TERMINAL,
        if prefers_wt { "tried" } else { "skipped" }
    );

    run_elevated_chain(prefers_wt, |candidate| launch_elevated(candidate, dir))
}

/// The arguments passed to `wt.exe` (NUL-terminated). The executable name is held by `lpFile`, so
/// it is not put here.
///
/// The quoting rules go through the same [`push_quoted`] as the normal version — `wt.exe` parses
/// the received string with `CommandLineToArgvW`, so even via `ShellExecuteExW` a trailing `\` must
/// be doubled.
fn elevated_parameters(dir: &Path) -> Vec<u16> {
    let mut parameters: Vec<u16> = "-d ".encode_utf16().collect();
    push_quoted(&mut parameters, &escape_wt_delimiters(dir.as_os_str()));
    parameters.push(0);
    parameters
}

/// Launches one candidate with the `runas` verb.
///
/// What is passed to `lpFile` is the **absolute path** returned by [`resolve_program`]. Passing a
/// bare name would resolve it in a search order that includes the current directory, and the user
/// would give UAC consent to an exe of the same name placed there (PR #1629 review finding; the
/// reason is in [`process_launch`](crate::infrastructure::process_launch)).
fn launch_elevated(candidate: &TerminalCandidate, dir: &Path) -> Attempt {
    let Some(program) = resolve_program(candidate.program) else {
        // It is nowhere in the searched places = that candidate is not there. The next candidate
        // may be tried.
        return Attempt::Missing;
    };
    // **Being an absolute path is not a trust boundary** — `PATH` normally contains directories the
    // user can rewrite (measured: the real `wt.exe` is in `%LOCALAPPDATA%\Microsoft\WindowsApps`,
    // where the user has FullControl). If a replaceable real entity is handed to `runas`, the user
    // consents to a different binary while believing it is the intended terminal.
    if !elevation_trust::is_admin_only_writable(Path::new(&program)) {
        return Attempt::Untrusted;
    }
    let file = to_wide(&program);
    let directory = to_wide(dir.as_os_str());
    let parameters = candidate.dir_as_arg.then(|| elevated_parameters(dir));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // Do not let the shell show an error dialog. We return failures as a toast (if it were
        // allowed, a modal would appear for every "not found" candidate and the fallback would not
        // work).
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: parameters
            .as_ref()
            .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: `info` is a valid `SHELLEXECUTEINFOW` with `cbSize` filled in. `lpVerb` is a static
    //         NUL-terminated string, and the three buffers that `lpFile` / `lpParameters` /
    //         `lpDirectory` point to are NUL-terminated and live during the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Attempt::Started,
        Err(error) => classify_failure(win32_code(&error), error.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// Converts a NUL-terminated command line back to a string for easy comparison.
    /// Only the test that handles input that is not valid UTF-16 compares as a `Vec<u16>`.
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("valid UTF-16")
    }

    /// The order of the candidates is "Windows Terminal → PowerShell 7 → Windows PowerShell"
    /// (#877). If reversed, plain PowerShell would open even in an environment that has Windows
    /// Terminal.
    #[test]
    fn candidates_are_ordered_from_the_most_preferred() {
        let programs: Vec<_> = CANDIDATES.iter().map(|c| c.program).collect();
        assert_eq!(programs, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// The value when "Windows Console Host" is chosen **explicitly** (measured on 2026-08-13 by
    /// switching the settings UI). That it is not the zero GUID is the crux of this Issue.
    const CONSOLE_HOST: &str = "{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}";

    /// When the setting cannot be read (unset, or Windows 10 where the key does not exist, etc.),
    /// `wt.exe` is tried first as at present (#1503). If this were false, Windows Terminal users
    /// would always get conhost in an environment with no handoff mechanism.
    #[test]
    fn missing_setting_keeps_windows_terminal_first() {
        assert!(prefers_windows_terminal(None));
    }

    /// "Let Windows decide" (the zero GUID) = the state where no terminal was chosen also tries
    /// `wt.exe` first.
    ///
    /// **If this were put on the skipping side, the behavior would change even for environments
    /// where the setting was never touched** (on this development machine the handoff target is
    /// measured to be conhost). What #1503 fixes is "I changed it but it is not reflected", not the
    /// default of people who did not touch it.
    #[test]
    fn let_windows_decide_keeps_windows_terminal_first() {
        assert!(prefers_windows_terminal(Some(
            "{00000000-0000-0000-0000-000000000000}"
        )));
    }

    /// If the default is Windows Terminal, `wt.exe` is used (to open with the default profile).
    /// The presence of braces, letter case, and surrounding whitespace do not matter — the registry
    /// spelling can vary by environment, so matching only one form would silently break the
    /// following.
    #[test]
    fn windows_terminal_clsid_keeps_windows_terminal_first() {
        for value in [
            "{E12CFF52-A866-4C77-9A90-F570A7AA2C6B}",
            "e12cff52-a866-4c77-9a90-f570a7aa2c6b",
            "  {e12cff52-A866-4C77-9A90-F570A7AA2C6B}  ",
        ] {
            assert!(
                prefers_windows_terminal(Some(value)),
                "{value} is Windows Terminal"
            );
        }
    }

    /// If Windows Console Host was **chosen** as the default, `wt.exe` is skipped (the core of
    /// #1503). When it is skipped and `pwsh` is started in a new console, the OS handoff decides
    /// conhost as the host.
    #[test]
    fn console_host_clsid_skips_windows_terminal() {
        assert!(!prefers_windows_terminal(Some(CONSOLE_HOST)));
        // The same decision even in lowercase and without braces (does not depend on the registry
        // spelling).
        assert!(!prefers_windows_terminal(Some(
            "b23d10c0-e52e-411e-9d5b-c09fdf709c7d"
        )));
    }

    /// An unknown CLSID (a third-party terminal, Windows Terminal Preview, etc.) is also on the
    /// skipping side. Opening with `wt.exe` would bring up a terminal other than the one the user
    /// chose, so it is left to the handoff.
    #[test]
    fn unknown_clsid_skips_windows_terminal() {
        assert!(!prefers_windows_terminal(Some(
            "{DEADBEEF-0000-0000-0000-000000000000}"
        )));
    }

    /// Only Windows Terminal is skipped, and the order on the PowerShell side does not change.
    #[test]
    fn skipping_windows_terminal_leaves_the_powershell_order() {
        let tried =
            |prefers_wt| -> Vec<&str> { candidates_for(prefers_wt).map(|c| c.program).collect() };
        assert_eq!(tried(true), vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
        assert_eq!(tried(false), vec!["pwsh.exe", "powershell.exe"]);
    }

    /// The toast when everything fails names **only the products that were tried**. Making the user
    /// look for Windows Terminal although `wt.exe` was skipped would be misleading guidance.
    #[test]
    fn failure_message_names_only_what_was_tried() {
        assert!(failure_message(true).contains("Windows Terminal"));
        assert!(!failure_message(false).contains("Windows Terminal"));
        assert!(failure_message(false).contains("PowerShell"));
    }

    /// A resolved executable path. A fixed value is used so as not to depend on the real
    /// environment's resolution result, and it is made one **containing whitespace**
    /// (`C:\Program Files\PowerShell\7\pwsh.exe` is the real form).
    fn program() -> OsString {
        OsString::from(r"C:\Program Files\Fake\term.exe")
    }

    /// **The executable's path is also quoted** (#1360 / PR #1629). The resolved location can
    /// contain whitespace, and placed bare it would try to launch `C:\Program`.
    #[test]
    fn the_program_path_is_quoted_too() {
        for candidate in CANDIDATES {
            let command_line = command_line_for(&program(), candidate, Path::new(r"C:\work"));
            assert!(
                text(&command_line).starts_with(r#""C:\Program Files\Fake\term.exe""#),
                "{} does not quote the executable: {}",
                candidate.program,
                text(&command_line)
            );
        }
    }

    /// `-d <dir>` is passed to Windows Terminal, because with `lpCurrentDirectory` alone it would
    /// open at the default profile's starting directory.
    #[test]
    fn windows_terminal_receives_the_directory_as_an_argument() {
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"C:\work\project"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\wt\wt.exe" -d "C:\work\project""#
        );
    }

    /// The PowerShell family takes no arguments (the starting position is decided by
    /// `lpCurrentDirectory` alone).
    #[test]
    fn powershell_takes_no_arguments() {
        for candidate in &CANDIDATES[1..] {
            let command_line = command_line_for(
                OsStr::new(r"C:\ps\shell.exe"),
                candidate,
                Path::new(r"C:\work"),
            );
            assert_eq!(
                text(&command_line),
                r#""C:\ps\shell.exe""#,
                "no arguments are passed to {}",
                candidate.program
            );
        }
    }

    /// A trailing `\` is doubled to protect the closing quote. With `"C:\"` as is,
    /// `CommandLineToArgvW` regards the quote as already escaped, and `C:"` is passed to `wt.exe`
    /// (this always happens for a drive root).
    ///
    /// The verification of the quoting rules themselves is in
    /// [`process_launch`](crate::infrastructure::process_launch), so here it checks only that
    /// **this route actually goes through those rules**.
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"C:\"),
        );
        assert_eq!(text(&command_line), r#""C:\wt\wt.exe" -d "C:\\""#);
    }

    /// A UNC share (`\\server\share`) is also passed as is (#877). Windows Terminal can use a UNC
    /// path as the starting directory, so it can be treated the same as a local drive. The leading
    /// `\\` is not right before a quote, so it is not doubled.
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"\\server\share\docs"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\wt\wt.exe" -d "\\server\share\docs""#
        );
    }

    /// Every `;` in the folder reaches `wt.exe` as `\;` (#3215). Unescaped, `wt.exe` splits at it
    /// even inside the quotes and runs the rest as a new tab's command line (measured: a folder
    /// named `x;notepad` started Notepad).
    ///
    /// The last case is a folder whose name starts with `;`: its separator stays `\` and the `;`
    /// gets its own `\`, because sending `…\;b` as is makes `wt.exe` drop the separator.
    #[test]
    fn semicolons_in_the_directory_are_escaped_for_windows_terminal() {
        for (dir, expected) in [
            (
                r"C:\work\x;notepad",
                r#""C:\wt\wt.exe" -d "C:\work\x\;notepad""#,
            ),
            (r"C:\work\b;", r#""C:\wt\wt.exe" -d "C:\work\b\;""#),
            (r"C:\work\a;;b", r#""C:\wt\wt.exe" -d "C:\work\a\;\;b""#),
            (r"C:\work\;b", r#""C:\wt\wt.exe" -d "C:\work\\;b""#),
        ] {
            let command_line =
                command_line_for(OsStr::new(r"C:\wt\wt.exe"), &CANDIDATES[0], Path::new(dir));
            assert_eq!(text(&command_line), expected, "{dir}");
        }
    }

    /// A registered command line is recognized as Windows Terminal by the executable alone (#3243).
    ///
    /// Too narrow, and a folder name runs a command again; too wide, and another program receives
    /// a name with a stray `\` (a file that does not exist).
    #[test]
    fn windows_terminal_is_recognized_by_the_executable_name() {
        let existing = [
            "notepad.exe",
            r"C:\app\viewer.exe",
            r"C:\app\viewer",
            r"C:\apps\wt tools\viewer.exe",
            r"C:\app\run.cmd",
            r"C:\tools\wt",
            r"C:\tools\wt ..\nvim.exe",
        ];
        for (head, expected) in [
            ("wt", true),
            ("wt.exe", true),
            ("WT.EXE -d", true),
            ("  wt\t-d", true),
            ("wt.exe.", true),
            (r#""wt.exe" -d"#, true),
            (r#""C:\Program Files\WT\wt.exe" -d"#, true),
            (r"C:\Program Files\WT\wt.exe -d", true),
            (r"C:\Program Files\WT\wt", true),
            (r"C:\x.exe dir\wt.exe -d", true),
            (r"My Tools\wt.exe", true),
            (r#"C:\My Apps\wt.exe -p "a b""#, true),
            (r"C:\apps\wt.exe C:\app\viewer.exe", true),
            ("C:/apps/wt nvim", true),
            (r"C:\tools\wt ..\nvim.exe", true),
            ("C:wt.exe", true),
            ("", false),
            ("wtd.exe", false),
            ("notwt.exe", false),
            ("wt.com", false),
            (r"C:\wt.exe\notepad.exe", false),
            (r"C:\wt\notepad.exe", false),
            (r"C:\apps\wt tools\viewer.exe -r", false),
            ("notepad.exe wt.exe", false),
            (r"notepad.exe ..\wt", false),
            (r"C:\app\viewer.exe C:\app\wt.exe", false),
            (r"C:\app\viewer /wt", false),
            (r"C:\app\run.cmd ..\wt", false),
            (r#"C:\app\viewer "wt.exe""#, false),
            (r#""C:\app\viewer.exe" wt.exe"#, false),
            ("cmd.exe /c wt -d", false),
        ] {
            let wide: Vec<u16> = head.encode_utf16().collect();
            let result = launches_windows_terminal_with(&wide, &|c| existing.contains(&c));
            assert_eq!(result, expected, "{head}");
        }
    }

    /// The probe adds `.exe` to a name without an extension, as `CreateProcessW` does, for a bare
    /// name and for a path alike (#3243). Without it, `C:\app\viewer /wt` would count as `wt`.
    ///
    /// It also looks in our own executable's folder, which [`resolve_program`] does not: a viewer
    /// placed there is what `viewer.exe .\wt` launches.
    #[test]
    fn the_program_probe_adds_the_extension() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        std::fs::write(dir.path().join("viewer.exe"), b"").expect("a file");
        let path = |name: &str| dir.path().join(name).display().to_string();

        assert!(program_exists(&path("viewer")));
        assert!(program_exists(&path("viewer.exe")));
        assert!(!program_exists(&path("viewer.com")));
        assert!(program_exists("powershell") || program_exists("cmd"));
        assert!(!program_exists("nextfiler-no-such-program"));
        let own = std::env::current_exe().expect("the test executable");
        let own = own.file_name().expect("a name").to_string_lossy();
        assert!(resolve_program(&own).is_none(), "only in our folder");
        assert!(program_exists(&own));
    }

    // ===== Opening as administrator (#1360) =====

    /// The elevated route escapes `;` too (#3215). It normally does not reach `wt.exe` (the
    /// WindowsApps alias is not trusted for elevation), but an installation in an admin-only folder
    /// would otherwise run the injected command **elevated**.
    #[test]
    fn elevated_parameters_escape_semicolons() {
        let parameters = elevated_parameters(Path::new(r"C:\work\x;notepad"));
        assert_eq!(text(&parameters), r#"-d "C:\work\x\;notepad""#);
    }

    /// The arguments passed to `wt.exe` on the elevated route **do not carry the executable name**
    /// (`lpFile` holds it). Passing the normal version's [`command_line_for`] as is would give
    /// `wt.exe wt.exe -d …`.
    #[test]
    fn elevated_parameters_carry_only_the_directory() {
        let parameters = elevated_parameters(Path::new(r"C:\work\project"));
        assert_eq!(text(&parameters), r#"-d "C:\work\project""#);
    }

    /// The quoting rules go through the same route as the normal version. Even via
    /// `ShellExecuteExW`, `wt.exe` parses the received string with `CommandLineToArgvW`, so without
    /// doubling a trailing `\` a drive root breaks.
    #[test]
    fn elevated_parameters_double_trailing_backslashes() {
        let parameters = elevated_parameters(Path::new(r"C:\"));
        assert_eq!(text(&parameters), r#"-d "C:\\""#);
    }

    /// Only not-installed moves on to the next candidate.
    #[test]
    fn missing_programs_allow_the_next_candidate() {
        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_NO_ASSOCIATION.0,
        ] {
            assert_eq!(
                classify_failure(Some(code), "見つからない".to_string()),
                Attempt::Missing,
                "{code} is treated as not installed"
            );
        }
    }

    /// If "No" is chosen at UAC, cut off.
    #[test]
    fn user_refusal_is_classified_as_cancelled() {
        assert_eq!(
            classify_failure(Some(ERROR_CANCELLED.0), "拒否".to_string()),
            Attempt::Cancelled
        );
    }

    /// **Unknown failures are on the cut-off side** (the design of [`classify_failure`]). If this
    /// fell to [`Attempt::Missing`], in an environment where elevation is prohibited the UAC
    /// consent dialog would appear as many times in a row as there are candidates.
    #[test]
    fn unknown_failures_stop_the_chain_instead_of_falling_through() {
        // `ERROR_ACCESS_DENIED` (5) is not "not there", so it cannot move on to the next.
        let attempt = classify_failure(Some(5), "アクセスが拒否されました".to_string());
        assert_eq!(
            attempt,
            Attempt::Failed("アクセスが拒否されました".to_string())
        );
    }

    /// A Win32 code is extracted only from the `HRESULT_FROM_WIN32` form (`0x8007xxxx`). If a
    /// COM-derived HRESULT were read as a Win32 code, then when its low 16 bits happened to match
    /// [`ERROR_FILE_NOT_FOUND`], it would be treated as not installed and move on to the next
    /// candidate.
    ///
    /// The extraction itself is pinned by the tests on the shared helper side (#1673). What this
    /// measures is **that this caller actually goes through that helper** — even if only the helper
    /// were fixed, the branch would stay dead if the caller kept comparing the raw HRESULT.
    #[test]
    fn win32_code_is_extracted_only_from_win32_facility_hresults() {
        let win32 =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_04C7u32 as i32));
        assert_eq!(win32_code(&win32), Some(ERROR_CANCELLED.0));
        assert_eq!(
            classify_failure(win32_code(&win32), String::new()),
            Attempt::Cancelled
        );

        // `E_INVALIDARG` (0x80070057) is in the Win32 facility, so it is 0x57 as is.
        let invalid_arg =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0057u32 as i32));
        assert_eq!(win32_code(&invalid_arg), Some(0x57));

        // `E_FAIL` (0x80004005) is not in the Win32 facility → no code (i.e. it falls to Failed).
        let e_fail =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005u32 as i32));
        assert_eq!(win32_code(&e_fail), None);
        assert!(matches!(
            classify_failure(win32_code(&e_fail), String::new()),
            Attempt::Failed(_)
        ));
    }

    /// Runs the chain while recording the order in which candidates were tried.
    fn chain_with(outcomes: Vec<Attempt>) -> (Result<TerminalLaunch, AppError>, Vec<&'static str>) {
        let mut tried = Vec::new();
        let mut remaining = outcomes.into_iter();
        let result = run_elevated_chain(true, |candidate| {
            tried.push(candidate.program);
            remaining
                .next()
                .expect("tried more candidates than there are")
        });
        (result, tried)
    }

    /// It stops at the first candidate that could be launched.
    #[test]
    fn elevated_chain_stops_at_the_first_started_candidate() {
        let (result, tried) = chain_with(vec![Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe"]);
    }

    /// If not installed, it tries the next.
    #[test]
    fn elevated_chain_falls_through_missing_candidates() {
        let (result, tried) = chain_with(vec![Attempt::Missing, Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe"]);
    }

    /// **If UAC is refused, the remaining candidates are not tried** (the crux of #1360). If this
    /// slipped through, the next consent dialog would appear every time "No" is pressed.
    #[test]
    fn refusing_uac_does_not_prompt_for_the_remaining_candidates() {
        let (result, tried) = chain_with(vec![Attempt::Cancelled]);
        assert_eq!(result.unwrap(), TerminalLaunch::Cancelled);
        assert_eq!(
            tried,
            vec!["wt.exe"],
            "another candidate was tried after the refusal"
        );
    }

    /// It also cuts off when elevation itself fails. The notification is
    /// [`AppError::ElevationFailed`] — not "check the installation".
    #[test]
    fn elevation_failure_stops_the_chain_and_reports_the_reason() {
        let (result, tried) = chain_with(vec![Attempt::Failed("拒否されました".to_string())]);
        assert!(matches!(
            result,
            Err(AppError::ElevationFailed(ref message)) if message == "拒否されました"
        ));
        assert_eq!(tried, vec!["wt.exe"]);
    }

    /// **An untrusted real entity is skipped and the next candidate is tried** (#1360 / PR #1629).
    ///
    /// In measurement on this machine, the real `wt.exe` is in
    /// `%LOCALAPPDATA%\Microsoft\WindowsApps` where the user has FullControl, so the administrator
    /// terminal falls to `pwsh`. UAC has not been shown, so continuing does not add consent dialogs
    /// (the reason it does not cut off, unlike `Cancelled`).
    #[test]
    fn untrusted_candidates_are_skipped_and_the_next_one_is_used() {
        let (result, tried) = chain_with(vec![Attempt::Untrusted, Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe"]);
    }

    /// If the candidates run out after skipping untrusted ones, the result is
    /// [`AppError::ElevationUntrusted`], not "check the installation". **The real entity was there
    /// but was not used**, so the user must not be sent to investigate a nonexistent cause (not
    /// installed).
    #[test]
    fn exhausting_untrusted_candidates_does_not_blame_a_missing_install() {
        let (result, tried) = chain_with(vec![
            Attempt::Untrusted,
            Attempt::Untrusted,
            Attempt::Untrusted,
        ]);
        assert!(matches!(result, Err(AppError::ElevationUntrusted)));
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// Even when "not there" and "untrusted" are mixed, if even one was skipped as untrusted, the
    /// guidance is on the [`AppError::ElevationUntrusted`] side. If the not-installed treatment
    /// won, the guidance would be misleading.
    #[test]
    fn a_single_untrusted_skip_decides_the_message() {
        let (result, _) = chain_with(vec![Attempt::Untrusted, Attempt::Missing, Attempt::Missing]);
        assert!(matches!(result, Err(AppError::ElevationUntrusted)));
    }

    /// Only when all candidates run out as not installed does it merge into the same "check the
    /// installation" as the normal version ([`AppError::ExternalOpenFailed`]).
    #[test]
    fn exhausting_every_candidate_reports_what_was_tried() {
        let (result, tried) =
            chain_with(vec![Attempt::Missing, Attempt::Missing, Attempt::Missing]);
        assert!(matches!(
            result,
            Err(AppError::ExternalOpenFailed(ref names)) if names == failure_message(true)
        ));
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// The elevated route also follows #1503's "following the default terminal application". This
    /// confirms that the candidate sequence is shared with the normal version; if separated, only
    /// the administrator side would keep opening `wt.exe`.
    #[test]
    fn elevated_chain_skips_windows_terminal_when_the_default_is_not_wt() {
        let mut tried = Vec::new();
        let _ = run_elevated_chain(false, |candidate| {
            tried.push(candidate.program);
            Attempt::Missing
        });
        assert_eq!(tried, vec!["pwsh.exe", "powershell.exe"]);
    }

    /// A folder name that is not valid UTF-16 (a lone surrogate) is not lost either (review finding
    /// P2).
    ///
    /// Going through `to_string_lossy()` replaces the surrogate with U+FFFD, and a **different path
    /// that does not exist** is passed to both `wt.exe` and `lpCurrentDirectory`, so the launch of
    /// every candidate fails.
    #[test]
    fn lone_surrogates_in_folder_names_survive() {
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>\`
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x005C];
        let dir = OsString::from_wide(&raw);

        let command_line =
            command_line_for(OsStr::new(r"C:\wt\wt.exe"), &CANDIDATES[0], Path::new(&dir));

        let mut expected: Vec<u16> = r#""C:\wt\wt.exe" -d ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        // Double the trailing `\` and then close.
        expected.extend("\\\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // The replacement character (U+FFFD) is not mixed in.
        assert!(!command_line.contains(&0xFFFD));
    }
}
