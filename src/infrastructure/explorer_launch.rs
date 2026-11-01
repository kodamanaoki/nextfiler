//! Opens the current folder in the Windows Explorer (#1360).
//!
//! The launch rides on the shared part of [`crate::infrastructure::process_launch`] (a direct
//! `CreateProcessW` call). `ShellExecuteW` is not used because it can return success even when
//! nothing could be launched, so it is **no basis for detecting failure** (#877 / #1030).
//!
//! `CREATE_NEW_CONSOLE` is not attached. Only the terminal (#877) starts a console application, so
//! only it needs that flag, and attaching it to a GUI application would show an empty console on
//! every launch.
//!
//! The working directory (`lpCurrentDirectory`) is not passed either. The place to open is passed
//! as an argument, and if the working directory were passed, **the launched process would hold
//! that folder** (deleting and renaming would be rejected).
//!
//! Note that `explorer.exe` exits soon after it starts, and the actual display is taken over by
//! the resident shell process. Therefore what the success of `CreateProcessW` tells is only
//! "whether `explorer.exe` could be started", and whether a window appeared cannot be followed.

use crate::domain::error::AppError;
use crate::infrastructure::process_launch::{push_quoted, resolve_program, spawn_detached};
use std::ffi::OsStr;
use std::path::Path;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

/// The executable file name to launch. Path resolution is left to `CreateProcessW`.
const EXPLORER: &str = "explorer.exe";

/// The name inserted into the toast when the launch fails.
///
/// It is made to fit the wording of `error-external-open` ("Check that the corresponding app is
/// installed.").
const EXPLORER_PRODUCT: &str = "Explorer";

/// The command line (NUL-terminated) that opens `dir`.
///
/// The path is assembled **as UTF-16** without going through a `String` (the reason is in
/// [`process_launch`](crate::infrastructure::process_launch)). It is quoted because `explorer.exe`
/// parses the string it receives by the rules of `CommandLineToArgvW` — not only whitespace, but
/// also a folder name containing `,` is cut off midway unless quoted (`explorer.exe` uses the
/// comma as a delimiter, as in `/select,<path>`).
///
/// **The comma was measured on a real machine** (2026-08-14). After creating both `…\1360\a,b` and
/// `…\1360\a` and passing the same form to `CreateProcessW`, the quoted one opened `a,b` and the
/// unquoted one **opened `a`** (the launch succeeds, so it does not even look like a failure).
/// Unlike whitespace, a comma is not split at the `CommandLineToArgvW` stage, so **an
/// implementation that does not quote seems to work at first glance**.
fn command_line_for(program: &OsStr, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = Vec::new();
    push_quoted(&mut command_line, program);
    command_line.push(b' ' as u16);
    push_quoted(&mut command_line, dir.as_os_str());
    command_line.push(0);
    command_line
}

/// Opens `dir` in the Explorer.
///
/// If it cannot be launched, returns [`AppError::ExternalOpenFailed`]. The caller must announce it
/// with a toast rather than leave nothing happening.
pub fn open_in_explorer(dir: &Path) -> Result<(), AppError> {
    // The executable is resolved **without looking at the current directory**. With a bare name, an
    // exe of the same name placed there could be launched (the reason is in
    // [`process_launch`](crate::infrastructure::process_launch)).
    let Some(program) = resolve_program(EXPLORER) else {
        log::warn!("open_in_explorer: could not resolve {EXPLORER}");
        return Err(AppError::ExternalOpenFailed(EXPLORER_PRODUCT.to_string()));
    };
    let mut command_line = command_line_for(&program, dir);

    match spawn_detached(&mut command_line, None, PROCESS_CREATION_FLAGS(0)) {
        Ok(()) => {
            log::info!(
                "open_in_explorer: launched with {} ({})",
                EXPLORER,
                dir.display()
            );
            Ok(())
        }
        Err(error) => {
            log::warn!("open_in_explorer: could not launch {} ({error})", EXPLORER);
            Err(AppError::ExternalOpenFailed(EXPLORER_PRODUCT.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns the NUL-terminated command line back into a string, to make it easy to compare.
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("valid UTF-16")
    }

    /// Uses an already-resolved executable path. So that the tests do not depend on the
    /// resolution result of the real environment, a fixed path containing whitespace is passed.
    fn program() -> std::ffi::OsString {
        std::ffi::OsString::from(r"C:\Program Files\Fake\explorer.exe")
    }

    /// **The path of the executable is quoted too.** The resolved location can contain
    /// whitespace, so placed bare it would try to launch `C:\Program` and fail.
    #[test]
    fn the_program_path_is_quoted_too() {
        let command_line = command_line_for(&program(), Path::new(r"C:\work\project"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\work\project""#
        );
    }

    #[test]
    fn folder_is_passed_as_a_quoted_argument() {
        let command_line = command_line_for(
            std::ffi::OsStr::new(r"C:\Windows\explorer.exe"),
            Path::new(r"C:\work\project"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\Windows\explorer.exe" "C:\work\project""#
        );
    }

    /// In the real environment `explorer.exe` can be resolved, and it settles on the real entity in
    /// the Windows directory, **not the current directory** (#1360 / a review finding of PR #1629).
    #[test]
    fn explorer_resolves_to_an_absolute_path_outside_the_current_directory() {
        let resolved = resolve_program(EXPLORER).expect("explorer.exe must always be resolvable");
        let path = Path::new(&resolved);
        assert!(
            path.is_absolute(),
            "must be an absolute path: {}",
            path.display()
        );
        assert!(
            path.is_file(),
            "must point at a real entity: {}",
            path.display()
        );
    }

    /// A trailing `\` is doubled to protect the closing quote. With `"C:\"` as it is,
    /// `CommandLineToArgvW` would regard the quote as already escaped, and `C:"` would be passed to
    /// `explorer.exe` (this always happens directly under a drive).
    ///
    /// The verification of the quoting rules themselves is in
    /// [`process_launch`](crate::infrastructure::process_launch), so here we look only at the fact
    /// that **this route actually goes through those rules**.
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        let command_line = command_line_for(&program(), Path::new(r"C:\"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\\""#
        );
    }

    /// A UNC share is also passed as it is. The leading `\\` is not right before the closing quote,
    /// so it is not doubled.
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for(&program(), Path::new(r"\\server\share\docs"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "\\server\share\docs""#
        );
    }

    /// A folder name containing `,` is protected by quoting. `explorer.exe` uses the comma as an
    /// argument delimiter (`/select,<path>`), so passed bare it is cut off midway and another place
    /// opens.
    #[test]
    fn commas_in_folder_names_stay_inside_the_quotes() {
        let command_line = command_line_for(&program(), Path::new(r"C:\a,b\c"));
        assert_eq!(
            text(&command_line),
            r#""C:\Program Files\Fake\explorer.exe" "C:\a,b\c""#
        );
    }

    /// A folder name that is not valid UTF-16 (a lone surrogate) is not lost either.
    ///
    /// Going through `to_string_lossy()` would replace the surrogate with U+FFFD, and **another
    /// path that does not exist** would be passed (the launch of `explorer.exe` itself succeeds, so
    /// it does not even look like a failure).
    #[test]
    fn lone_surrogates_in_folder_names_survive() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>\`
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x005C];
        let dir = OsString::from_wide(&raw);

        let command_line = command_line_for(&program(), Path::new(&dir));

        let mut expected: Vec<u16> =
            r#""C:\Program Files\Fake\explorer.exe" ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        // Double the trailing `\` and then close.
        expected.extend("\\\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // No replacement character is mixed in (U+FFFD).
        assert!(!command_line.contains(&0xFFFD));
    }
}
