//! Opens files with an external app registered in the settings (#855 viewer / #1490 editor).
//!
//! The target is neither the "default app of the association" (`X` =
//! [`ShellActionFileSystem::execute`]) nor the "edit verb" (`E` with no explicit specification),
//! but **an app the user registered in the settings**. The setting is a command-line prefix of
//! [`AppConfig::viewer_command`](crate::domain::config::AppConfig::viewer_command) /
//! [`AppConfig::editor_command`](crate::domain::config::AppConfig::editor_command), and here the
//! path of the target file is appended to its end as an argument and launched.
//!
//! # A single implementation of the prefix convention
//!
//! The viewer (#855) and the editor (#1490) follow **the same convention** (one prefix; quoting on
//! the prefix side is the user's responsibility; only the trailing path is quoted by us), so both
//! the assembly and the launch are put in this one place. The per-extension dispatch (#1358 /
//! #1384) is also planned to ride on the same convention, and it presupposes that there is exactly
//! one place to add it. If the convention split in two, "a way of writing that works with `V` does
//! not work with `E`" would happen — the other style, whose division of quoting responsibility
//! differs (the #867 user command), is separated in
//! [`user_command_launch`](crate::infrastructure::user_command_launch).
//!
//! The launch is left to the common part of
//! [`process_launch`](crate::infrastructure::process_launch) (a direct `CreateProcessW` call,
//! assembling in UTF-16). Unlike the terminal (#877), `CREATE_NEW_CONSOLE` is not attached — the
//! viewer assumes a GUI app, and attaching it would show an empty console window on every launch.
//!
//! ## Only executable images are supported (`.bat` / `.cmd` are out of scope)
//!
//! The public contract of `CreateProcessW` requires that, to run a batch file, `lpApplicationName`
//! be `cmd.exe` and `lpCommandLine` be `/c` + the batch name, and it does not make the case where
//! `lpApplicationName` is `None` an exception. In measurement a batch file runs even via `None`,
//! but that is an **undocumented fallback**, not a guaranteed launch route.
//!
//! So the settings dialog's "Browse…" filter presents only `*.exe` / `*.com` and does not show
//! batch files as "supported" (PR #1272 review). To officially support scripts, it would be
//! necessary to branch explicitly to `cmd.exe /d /s /c` here and fix the quoting rules — since that
//! changes the division of quoting responsibility from the current design, which passes the prefix
//! through as is, design it separately before adding it.
//!
//! Note that the input field is free-form, so the user writing a batch file's path on their own
//! judgment is not prevented in itself. If it cannot be launched, it comes back as
//! [`AppError::ExternalOpenFailed`] in a toast.
//!
//! # Assembling the command line
//!
//! The prefix is placed at the head **as is**. This is to pass a registration with arguments
//! (`"C:\…\notepad++.exe" -multiInst`) through unchanged; if we added quotes ourselves, it would be
//! treated as part of the executable name. Only the trailing target path is added, and it is always
//! enclosed in quotes (so that a path containing whitespace does not split into several arguments).
//!
//! When the prefix launches Windows Terminal (`wt` / `wt.exe`), every `;` in the **added paths** is
//! escaped, because `wt.exe` splits its arguments there even inside quotes (#3243). A `;` the user
//! wrote in the prefix is left alone: it may chain `wt` subcommands on purpose.
//!
//! **Several paths can be passed** (`[editor] multiple = "together"` in #1490). The sequence
//! becomes a whitespace-separated argument list as is, and each is quoted independently. Calling
//! with zero paths is a caller error: launching only the prefix with no arguments makes **the
//! editor open an empty window**, or, for an app that requires arguments, shows only a usage
//! display — either looks like "I pressed it and nothing happened".

use crate::domain::error::AppError;
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, spawn_tracked};
use crate::infrastructure::terminal_launch::{escape_wt_delimiters, launches_windows_terminal};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;
use windows::core::Owned;

const SPACE: u16 = b' ' as u16;

/// The upper limit of `CreateProcessW`'s `lpCommandLine` (the number of UTF-16 characters
/// including the terminating NUL).
///
/// This is the value of the public contract itself. Exceeding it makes process creation itself
/// fail, so it has to be measured on **the assembled result, not before assembling** (the length of
/// the prefix, the quotes, and the path separators all count).
pub const MAX_COMMAND_LINE: usize = 32_767;

/// The command line (NUL-terminated) for opening `paths` with `command` (the prefix).
///
/// The paths are assembled **in UTF-16** without going through `String` (the reason is in
/// [`process_launch`](crate::infrastructure::process_launch)).
fn command_line_for(command: &str, paths: &[PathBuf]) -> Vec<u16> {
    let mut command_line: Vec<u16> = command.encode_utf16().collect();
    let to_wt = launches_windows_terminal(&command_line);
    for path in paths {
        command_line.push(SPACE);
        if to_wt {
            push_quoted(&mut command_line, &escape_wt_delimiters(path.as_os_str()));
        } else {
            push_quoted(&mut command_line, path.as_os_str());
        }
    }
    command_line.push(0);
    command_line
}

/// Whether this one launch fits within `CreateProcessW`'s length limit (PR review P2 of #1490).
///
/// **The decision is made by actually assembling and measuring.** If a separate estimate such as
/// "sum of path lengths + α" were written, then when the quoting rules change (doubling a trailing
/// `\`, changing the separator), only the estimate would go stale, and "judged to fit but the
/// launch fails" would show up as a drift. The assembly runs twice per keystroke, but it is one
/// `Vec<u16>` of tens of thousands of characters, and it is not worth trading away correctness.
///
/// If this is false, the caller must refuse for a dedicated reason **without attempting the
/// launch**. If it attempted, `CreateProcessW` would fail, and [`AppError::ExternalOpenFailed`]
/// inserts the prefix, giving **guidance with a different cause**, "the registered editor is bad"
/// (confirmed on a real machine — with 200 long paths, not one opened and only "Could not open with
/// an external app (…)" appeared).
pub fn fits_command_line(command: &str, paths: &[PathBuf]) -> bool {
    command_line_for(command, paths).len() <= MAX_COMMAND_LINE
}

/// Opens `paths` with the registered external app `command` (one process).
///
/// If it cannot be launched, it returns [`AppError::ExternalOpenFailed`]. The caller must not stay
/// unresponsive and should notify with a toast (a typo in the registered path can be noticed only
/// here).
///
/// When `paths` is empty, it **returns success without launching**. This is so that an empty
/// selection does not open an empty window of the external app, and by convention the caller first
/// decides that there is no target and quietly returns (`Nothing` of `FileExecuteController`).
pub fn open_in_external_app(command: &str, paths: &[PathBuf]) -> Result<(), AppError> {
    if paths.is_empty() {
        return Ok(());
    }
    match launch(command, paths) {
        Ok(()) => {
            log::info!(
                "open_in_external_app: with {}, launched {} item(s)",
                command,
                paths.len()
            );
            Ok(())
        }
        Err(error) => {
            log::warn!(
                "open_in_external_app: failed to launch {} ({error})",
                command
            );
            // The wording (`error-external-open`) is "Check that the corresponding app is
            // installed.", so what is inserted is the registered content itself, which the user
            // can review in the settings.
            Err(AppError::ExternalOpenFailed(command.to_string()))
        }
    }
}

/// One launch. If the executable does not exist, `CreateProcessW` fails.
///
/// The working directory is not specified (i.e. the same as NextFiler's). The target is passed as
/// an absolute path, so it has no effect.
fn launch(command: &str, paths: &[PathBuf]) -> windows::core::Result<()> {
    let mut command_line = command_line_for(command, paths);
    spawn_detached(&mut command_line, None, PROCESS_CREATION_FLAGS(0))
}

/// Opens the single `path` with the registered external app `command` and **returns the process
/// handle** (#1458).
///
/// It is used, when editing a remote file (opening in the editor the copy fetched into a temporary
/// folder), to wait for the editor to exit and close the session. The assembly (prefix convention,
/// quoting) is shared with [`open_in_external_app`], and only the final launch changes to
/// `spawn_tracked`.
///
/// The returned handle refers to **the process that was launched**, and for an app that hands off
/// to an existing window and ends immediately (a single-instance editor), it exits before the user
/// finishes editing. The caller must not assume that exit means "the end of editing" and should
/// rely mainly on detecting a save (file watching).
///
/// Failure is mapped the same way as [`open_in_external_app`] ([`AppError::ExternalOpenFailed`]).
pub fn open_in_external_app_tracked(command: &str, path: &Path) -> Result<Owned<HANDLE>, AppError> {
    let paths = [path.to_path_buf()];
    let mut command_line = command_line_for(command, &paths);
    match spawn_tracked(&mut command_line, None, PROCESS_CREATION_FLAGS(0)) {
        Ok(process) => {
            log::info!("open_in_external_app_tracked: launched with {command}");
            Ok(process)
        }
        Err(error) => {
            log::warn!("open_in_external_app_tracked: failed to launch {command} ({error})");
            Err(AppError::ExternalOpenFailed(command.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Converts a NUL-terminated command line back to a string for easy comparison.
    /// Only the test that handles input that is not valid UTF-16 compares as a `Vec<u16>`.
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("valid UTF-16")
    }

    /// A shorthand for passing a single path (all the existing cases take this form).
    fn one(path: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(path)]
    }

    /// Whatever the form of the prefix, it is placed at the head as is, and only the target path is
    /// quoted and appended (#855).
    ///
    /// If we quoted the prefix ourselves, a registration with arguments would be treated as a
    /// single executable name as a whole and the launch would always fail. Conversely, if the
    /// target path were not quoted, a file name containing whitespace would split into several
    /// arguments and the viewer would try to open a "file that does not exist".
    #[test]
    fn the_prefix_is_passed_through_and_only_the_path_is_quoted() {
        // (description, registered prefix, target path, expected command line)
        let cases: [(&str, &str, &str, &str); 4] = [
            (
                "executable name only (left to PATH resolution)",
                "notepad.exe",
                r"C:\work\a.txt",
                r#"notepad.exe "C:\work\a.txt""#,
            ),
            (
                "an executable path containing whitespace is already quoted by the user",
                r#""C:\Program Files\Notepad++\notepad++.exe""#,
                r"C:\work\a.txt",
                r#""C:\Program Files\Notepad++\notepad++.exe" "C:\work\a.txt""#,
            ),
            (
                "a prefix with arguments also passes through as is",
                r#""C:\app\viewer.exe" -readonly --no-splash"#,
                r"C:\work\a.txt",
                r#""C:\app\viewer.exe" -readonly --no-splash "C:\work\a.txt""#,
            ),
            (
                "a target path containing whitespace is kept as one argument by quotes",
                "notepad.exe",
                r"C:\My Documents\report draft.txt",
                r#"notepad.exe "C:\My Documents\report draft.txt""#,
            ),
        ];

        for (desc, command, path, expected) in cases {
            let command_line = command_line_for(command, &one(path));
            assert_eq!(text(&command_line), expected, "{desc}");
        }
    }

    /// Multiple paths are quoted **one by one independently** and lined up after the prefix
    /// (`[editor] multiple = "together"` of #1490).
    ///
    /// If they were enclosed together in one pair of quotes, the editor would receive one name
    /// containing whitespace, resulting in "no such file" or the **creation of a new file** (the
    /// latter is hard to notice).
    #[test]
    fn multiple_paths_are_quoted_one_by_one() {
        let paths = [
            PathBuf::from(r"C:\work\a.txt"),
            PathBuf::from(r"C:\My Documents\b c.txt"),
            PathBuf::from(r"C:\work\d.txt"),
        ];
        let command_line = command_line_for("code.exe -n", &paths);
        assert_eq!(
            text(&command_line),
            r#"code.exe -n "C:\work\a.txt" "C:\My Documents\b c.txt" "C:\work\d.txt""#
        );
    }

    /// Every `;` in the added paths is escaped when the prefix launches `wt.exe`, and only then
    /// (#3243). Unescaped, `wt.exe` runs the part after it as a new tab's command line (measured: a
    /// file named `x;charmap` started Character Map). The `;` the user wrote stays.
    #[test]
    fn semicolons_in_paths_are_escaped_only_for_windows_terminal() {
        let paths = [
            PathBuf::from(r"C:\work\x;charmap"),
            PathBuf::from(r"C:\work\;b"),
        ];
        for (command, expected) in [
            (
                "wt.exe -w new ; nt nvim",
                r#"wt.exe -w new ; nt nvim "C:\work\x\;charmap" "C:\work\\;b""#,
            ),
            (
                r#""C:\My Apps\WT.exe""#,
                r#""C:\My Apps\WT.exe" "C:\work\x\;charmap" "C:\work\\;b""#,
            ),
            (
                "notepad.exe",
                r#"notepad.exe "C:\work\x;charmap" "C:\work\;b""#,
            ),
        ] {
            assert_eq!(text(&command_line_for(command, &paths)), expected);
        }
    }

    /// The length check counts the escapes too (#3243): a line that fits without them is refused
    /// when they push it over the limit.
    #[test]
    fn the_limit_counts_the_windows_terminal_escapes() {
        let fitting = |command: &str| {
            let overhead = command.len() + 4;
            let path = format!("{};", "x".repeat(MAX_COMMAND_LINE - overhead - 1));
            fits_command_line(command, &one(&path))
        };
        assert!(fitting("notepad.exe"));
        assert!(!fitting("wt.exe"));
    }

    /// The length check lets through up to exactly `MAX_COMMAND_LINE` **including the terminating
    /// NUL** (PR review P2 of #1490).
    ///
    /// It is measured at the boundary because the `CreateProcessW` contract is "32,767 characters
    /// including the terminating NUL" — forgetting to count the NUL would be one character too
    /// lenient, and the launch would fail **only at exactly the limit**. Working back from the path
    /// length, it builds both a sequence that fits exactly and one that exceeds by one character.
    #[test]
    fn the_command_line_limit_is_checked_inclusive_of_the_terminating_nul() {
        let command = "code.exe";
        // The length when one path is passed is "prefix + space + 2 quotes + path + NUL". Work back
        // to build a path that lines up exactly at the limit (there is no trailing `\`, so no
        // doubling occurs).
        let overhead = command.len() + 4;
        let exact = PathBuf::from("x".repeat(MAX_COMMAND_LINE - overhead));

        assert_eq!(
            command_line_for(command, std::slice::from_ref(&exact)).len(),
            MAX_COMMAND_LINE,
            "must be lined up exactly at the limit"
        );
        assert!(
            fits_command_line(command, std::slice::from_ref(&exact)),
            "exactly at the limit including the terminating NUL is let through"
        );

        // Exceeds by one character. Writing this with `<` would refuse unnecessarily **only at
        // exactly the limit**.
        let mut over = exact.clone().into_os_string();
        over.push("x");
        let over = [PathBuf::from(over)];
        assert_eq!(command_line_for(command, &over).len(), MAX_COMMAND_LINE + 1);
        assert!(
            !fits_command_line(command, &over),
            "even one character over is not let through"
        );
    }

    /// The check measures **the assembled result**, so the quotes and separators added for extra
    /// paths also count (PR #1902 review P2).
    ///
    /// An implementation that estimates from just the "sum of path lengths" misses 3 characters per
    /// path (a space and 2 quotes). With a sequence of tens of thousands of characters it drifts by
    /// several hundred characters, and the decision disagrees at the boundary.
    #[test]
    fn the_limit_counts_the_quoting_added_per_path() {
        let command = "code.exe";
        // Line up 2 paths for which "prefix + sum of raw path lengths + NUL" fits exactly at the
        // limit. A boundary that would pass unless the 3 characters per path (space + 2 quotes) are
        // counted.
        let budget = MAX_COMMAND_LINE - command.len() - 1;
        let paths = vec![
            PathBuf::from("x".repeat(budget / 2)),
            PathBuf::from("x".repeat(budget - budget / 2)),
        ];

        let raw: usize = paths.iter().map(|p| p.as_os_str().len()).sum();
        assert_eq!(
            raw + command.len() + 1,
            MAX_COMMAND_LINE,
            "must be a sequence that fits exactly by the sum of the raw path lengths alone"
        );
        assert!(
            command_line_for(command, &paths).len() > MAX_COMMAND_LINE,
            "must exceed once the quotes and separators are added"
        );
        assert!(
            !fits_command_line(command, &paths),
            "refused if measured on the assembled result"
        );
    }

    /// With an empty target, the command line is just the prefix (the launch side returns before
    /// getting here).
    ///
    /// It checks that the assembly **leaves no trailing whitespace**. If it did, with
    /// `CreateProcessW`'s `lpApplicationName` as `None`, resolution would search for the executable
    /// name including the trailing whitespace.
    #[test]
    fn no_paths_leaves_the_prefix_alone() {
        assert_eq!(text(&command_line_for("notepad.exe", &[])), "notepad.exe");
    }

    /// With zero targets, no launch is attempted at all (i.e. no empty window of the external app
    /// is opened).
    ///
    /// A nonexistent executable name is passed, so if it got as far as `launch` it would always be
    /// [`AppError::ExternalOpenFailed`]. That `Ok` is returned is proof that it was cut off
    /// earlier.
    #[test]
    fn no_paths_does_not_launch() {
        assert!(
            open_in_external_app("nextfiler-no-such-program.exe", &[]).is_ok(),
            "zero items returns success without attempting a launch"
        );
    }

    /// A file on a UNC share is also passed as is. The leading `\\` is not right before the closing
    /// quote, so it is not doubled (doubling it would make a different path). The verification of
    /// the quoting rules themselves is on the
    /// [`process_launch`](crate::infrastructure::process_launch) side.
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for("notepad.exe", &one(r"\\server\share\a.txt"));
        assert_eq!(text(&command_line), r#"notepad.exe "\\server\share\a.txt""#);
    }

    /// A file name that is not valid UTF-16 (a lone surrogate) is not lost either.
    ///
    /// Going through `to_string_lossy()` replaces the surrogate with U+FFFD, and a **different file
    /// that does not exist** is passed to the viewer (the launch happens, so it does not even look
    /// like a failure).
    #[test]
    fn lone_surrogates_in_file_names_survive() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let path = OsString::from_wide(&raw);

        let command_line = command_line_for("notepad.exe", &[PathBuf::from(&path)]);

        let mut expected: Vec<u16> = "notepad.exe \"".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.extend("\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // The replacement character (U+FFFD) is not mixed in.
        assert!(!command_line.contains(&0xFFFD));
    }
}
