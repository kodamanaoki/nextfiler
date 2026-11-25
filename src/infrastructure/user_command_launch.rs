//! Launching user-defined external commands (#867).
//!
//! It launches the "executable + argument template + working directory" registered in the
//! `[[user_commands]]` setting, filling it with values taken from the selection state. How to read
//! the template (the spelling of macros) is held by [`user_command`](crate::domain::user_command),
//! and this module handles only **inserting values and quoting**.
//!
//! # Division of quoting responsibility (the difference from the viewer, #855)
//!
//! The viewer's setting is "one command-line prefix", and quoting was the user's responsibility (to
//! pass a registration with arguments through as is). Here the executable and the arguments are
//! held separately, so **all quoting is done here**:
//!
//! - The executable: always quoted as one argument (the user need not enclose
//!   `C:\Program Files\...`). However, if the user has put `"` on it themselves, it is passed
//!   through as is (no double quoting).
//! - Paths inserted by macros: quoted one by one. `$MF` expands into **as many arguments as the
//!   number of checked items**.
//! - The literal parts of the template: as is, so as not to break the spelling of options
//!   (`--diff=`).
//!
//! When the executable is Windows Terminal (`wt` / `wt.exe`), every `;` in the inserted values is
//! also escaped, because `wt.exe` splits its arguments there even inside quotes (#3243). This
//! includes `$I`, whose initial value is the name of the cursor item. A `;` written in the template
//! is left alone: it may chain `wt` subcommands on purpose.
//!
//! Therefore there is no need to write `"$F"` in the template (writing it would double-quote).
//!
//! # When it cannot be launched
//!
//! When the value of a macro in use cannot be taken from the current selection state (one-pane
//! display although `$O` is used, no cursor row although `$F` is used), it does not launch and
//! returns [`MissingMacro`]. If the value were filled with an empty string and launched, the
//! external tool would act not on "missing arguments" but on **a different target** (often the
//! current directory).
//!
//! # Environment variables and `$I` (#1537)
//!
//! `%NAME%` is expanded to its value if defined (arguments, working directory, executable). If
//! undefined, it is output as `%NAME%`. The expansion result is not quoted (the user encloses it by
//! writing `"%X%"`). Expansion is not applied to the values of inserted macros (paths) — to protect
//! a `%` in a file name. When the input of `$I` is an empty string, it is treated as having no
//! value and does not launch (passing an empty argument would make the external tool act on a
//! different target).
//!
//! # Registrations launched repeatedly, one item at a time (#1345)
//!
//! [`MacroValues::per_marked_item`] builds the sequence of "values for each checked item". **It is
//! not decided here how many times to launch or whether to split at all** — matching whether the
//! template points to items (`CommandMacro::is_per_item`) against the `per_item` setting is done by
//! the caller, and this module handles only the conversion of values. [`run_user_command`] launches
//! one run and returns (it does not wait for exit), so passing the sequence in order is itself
//! "launching in mark order".

use crate::domain::user_command::{CommandMacro, Token};
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, to_wide};
use crate::infrastructure::terminal_launch::{escape_wt_delimiters, launches_windows_terminal};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

const SPACE: u16 = b' ' as u16;

/// The values inserted into macros. The caller (the UI) fills them from the current selection
/// state.
///
/// Paths are held as [`PathBuf`] without going through `String` (going through `to_string_lossy()`
/// would replace a lone surrogate with U+FFFD, and a different path that does not exist would be
/// passed to the external tool).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MacroValues {
    /// The full path of the cursor item (`$F` / `$N`). `None` if there is none.
    pub focused: Option<PathBuf>,
    /// The value for when **the caller specifies explicitly** the name used for `$N` (#1735). If
    /// unset, it is made from the `file_name()` of [`focused`](Self::focused).
    ///
    /// This is because there are things, like a tree drive root (`C:\`), that are **valid as a
    /// target yet have `file_name()` as `None`**. The only one who knows a name that cannot be
    /// derived mechanically from the path is the side that selected that node (items in the list
    /// always have a name, so nothing is supplied for them).
    pub focused_name: Option<OsString>,
    /// The current folder of the active pane (`$D`).
    pub current_dir: Option<PathBuf>,
    /// All checked items (`$MF`). If none is checked, the one cursor item goes in.
    pub marked: Vec<PathBuf>,
    /// The current folder of the opposite pane (`$O`). `None` in one-pane display.
    pub other_pane: Option<PathBuf>,
    /// The full path of the opposite pane's cursor item (`$OF` / `$OC` / `$OX`). `None` for
    /// one-pane display, `..`, or a non-local real entity.
    pub other_focused: Option<PathBuf>,
    /// All checked items of the opposite pane (`$MO`). If none is checked, the one cursor item goes
    /// in.
    pub other_marked: Vec<PathBuf>,
    /// The input value of `$I`. `None` before asking and for empty input (an empty string is
    /// treated as no value; passing an empty argument would make the external tool act on a
    /// different target).
    pub input: Option<OsString>,
    /// The folder of NextFiler's executable (`$~`).
    pub app_dir: Option<PathBuf>,
}

/// A macro that could not be launched because it had no value. The UI inserts which one is missing
/// into the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingMacro(pub CommandMacro);

impl MacroValues {
    /// Whether there is a value that can be inserted into this macro.
    ///
    /// It is public so that the pre-launch feasibility check (on the UI side) and the actual
    /// assembly use **the same decision**. If held separately, "judged launchable but rejected at
    /// assembly" would show up as a drift.
    pub fn has_value(&self, command_macro: CommandMacro) -> bool {
        !self.values(command_macro).is_empty()
    }

    /// Splits into values for each checked item (#1345). The order is that of
    /// [`marked`](Self::marked).
    ///
    /// In each element `$F` / `$N` / `$MF` point to that single item only, and `$D` / `$O` are left
    /// as they are — a macro that points to a place does not change per item. The opposite pane's
    /// values (the `$OF` family, `$MO`), `$I`, and `$~` are likewise left as they are (they do not
    /// change per checked item).
    ///
    /// # The condition for carrying over `focused_name`
    ///
    /// A name specified explicitly by the caller (the tree node of #1735) is carried over **only to
    /// the item that name pointed to**. If handed out unconditionally, splitting into several would
    /// make all of them the same name, and `$N` would be filled with "the name of another item"
    /// (the external tool succeeds, so it goes unnoticed). Elements it was not carried over to fall
    /// to the default route of deriving from the path.
    ///
    /// If `marked` is empty, it returns empty. The caller must not "skip iteration if the split
    /// result is empty" but **decide whether there is a value before splitting** — having no value
    /// for `$MF` is a reason to stop the launch ([`MissingMacro`]), not a state where launching
    /// zero times may count as success.
    pub fn per_marked_item(&self) -> Vec<MacroValues> {
        self.marked
            .iter()
            .map(|path| MacroValues {
                focused: Some(path.clone()),
                focused_name: (self.focused.as_deref() == Some(path.as_path()))
                    .then(|| self.focused_name.clone())
                    .flatten(),
                current_dir: self.current_dir.clone(),
                marked: vec![path.clone()],
                other_pane: self.other_pane.clone(),
                other_focused: self.other_focused.clone(),
                other_marked: self.other_marked.clone(),
                input: self.input.clone(),
                app_dir: self.app_dir.clone(),
            })
            .collect()
    }

    /// The sequence of values one macro expands to. Empty if there is no value.
    fn values(&self, command_macro: CommandMacro) -> Vec<OsString> {
        match command_macro {
            CommandMacro::FullPath => self.one(self.focused.as_deref()),
            // The name only (with the extension). If the caller specified a name explicitly, use
            // it, otherwise make it from the path. For a path with no parent such as a drive root,
            // `file_name()` is `None`, so with no explicit name either it is treated as having no
            // value (#867 / #1735).
            CommandMacro::Name => match &self.focused_name {
                Some(name) => vec![name.clone()],
                None => self.one(
                    self.focused
                        .as_deref()
                        .and_then(Path::file_name)
                        .map(Path::new),
                ),
            },
            CommandMacro::Dir => self.one(self.current_dir.as_deref()),
            CommandMacro::Marked => self
                .marked
                .iter()
                .map(|path| path.as_os_str().to_os_string())
                .collect(),
            CommandMacro::OtherPane => self.one(self.other_pane.as_deref()),
            CommandMacro::OtherFullPath => self.one(self.other_focused.as_deref()),
            CommandMacro::OtherName => self.one(
                self.other_focused
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(Path::new),
            ),
            CommandMacro::OtherStem => self
                .other_focused
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| vec![stem_of(name)])
                .unwrap_or_default(),
            CommandMacro::OtherMarked => self
                .other_marked
                .iter()
                .map(|path| path.as_os_str().to_os_string())
                .collect(),
            // Empty input has no value (do not launch with an empty argument).
            CommandMacro::Input => self
                .input
                .iter()
                .filter(|input| !input.is_empty())
                .cloned()
                .collect(),
            CommandMacro::AppDir => self.one(self.app_dir.as_deref()),
        }
    }

    fn one(&self, value: Option<&Path>) -> Vec<OsString> {
        value
            .map(|path| vec![path.as_os_str().to_os_string()])
            .unwrap_or_default()
    }
}

/// The file name with the extension removed (`$OX`). The rule is the same as
/// [`split_stem_ext`](crate::domain::file_name::split_stem_ext) (everything after the last `.` is
/// the extension; a leading dot only or a trailing dot is not treated as an extension). It may
/// contain a lone surrogate, so it is processed in UTF-16 units without going through `String`.
fn stem_of(name: &OsStr) -> OsString {
    let wide: Vec<u16> = name.encode_wide().collect();
    let dot = u16::from(b'.');
    let end = match wide.iter().rposition(|&unit| unit == dot) {
        Some(index) if index > 0 && index + 1 < wide.len() => index,
        _ => wide.len(),
    };
    OsString::from_wide(&wide[..end])
}

/// The lookup of environment variables. It is made injectable so that tests do not depend on the
/// real environment.
type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Assembles the command line for launching (NUL-terminated) from `program` and the expanded
/// template.
fn command_line_for(
    program: &str,
    tokens: &[Token],
    values: &MacroValues,
) -> Result<Vec<u16>, MissingMacro> {
    command_line_with(program, tokens, values, &|name| std::env::var_os(name))
}

fn command_line_with(
    program: &str,
    tokens: &[Token],
    values: &MacroValues,
    env: EnvLookup<'_>,
) -> Result<Vec<u16>, MissingMacro> {
    let mut command_line: Vec<u16> = Vec::new();
    let program = OsString::from_wide(&expand_env_only(program, env));
    push_program(&mut command_line, &program);

    let insertion = if launches_windows_terminal(&command_line) {
        Insertion::WindowsTerminalArgument
    } else {
        Insertion::Argument
    };
    let args = expand_with(tokens, values, insertion, env)?;
    if !args.is_empty() {
        command_line.push(SPACE);
        command_line.extend_from_slice(&args);
    }

    command_line.push(0);
    Ok(command_line)
}

/// Places the executable as one argument. If the user has already enclosed it in `"`, it is passed
/// through as is.
fn push_program(out: &mut Vec<u16>, program: &OsStr) {
    if program.encode_wide().next() == Some(u16::from(b'"')) {
        out.extend(program.encode_wide());
    } else {
        push_quoted(out, program);
    }
}

/// Outputs one environment variable in UTF-16. If undefined, it stays `%name%`.
fn push_env(out: &mut Vec<u16>, name: &str, env: EnvLookup<'_>) {
    match env(name) {
        Some(value) => out.extend(value.encode_wide()),
        None => {
            out.push(u16::from(b'%'));
            out.extend(name.encode_utf16());
            out.push(u16::from(b'%'));
        }
    }
}

/// Expands only `%NAME%` without interpreting `$` (for the executable field).
fn expand_env_only(text: &str, env: EnvLookup<'_>) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for token in crate::domain::user_command::parse_env_only(text) {
        match token {
            Token::Literal(text) => out.extend(text.encode_utf16()),
            Token::Env(name) => push_env(&mut out, &name, env),
            Token::Macro(_) => unreachable!("parse_env_only never returns a macro"),
        }
    }
    out
}

/// How [`expand_with`] puts a macro value into the result.
#[derive(Debug, Clone, Copy)]
enum Insertion {
    /// As is, for a string that is "not interpreted as one argument", such as a working directory.
    /// If enclosed, the `"` would be treated as part of the path and it would become a directory
    /// that does not exist.
    Verbatim,
    /// Enclosed in Win32 quoting rules, for a command line.
    Argument,
    /// [`Argument`](Self::Argument) for `wt.exe`, with `;` escaped as well (#3243).
    WindowsTerminalArgument,
}

/// Expands a token sequence into a UTF-16 string. `insertion` applies to the macro values only.
fn expand_with(
    tokens: &[Token],
    values: &MacroValues,
    insertion: Insertion,
    env: EnvLookup<'_>,
) -> Result<Vec<u16>, MissingMacro> {
    let mut out: Vec<u16> = Vec::new();
    for token in tokens {
        match token {
            Token::Literal(text) => out.extend(text.encode_utf16()),
            // The expansion result is not quoted. It is not applied to inserted macro values (those
            // are output directly in the arm below).
            Token::Env(name) => push_env(&mut out, name, env),
            Token::Macro(command_macro) => {
                let expanded = values.values(*command_macro);
                if expanded.is_empty() {
                    return Err(MissingMacro(*command_macro));
                }
                for (index, value) in expanded.iter().enumerate() {
                    // Multiple values (`$MF`) become separate whitespace-separated arguments.
                    if index > 0 {
                        out.push(SPACE);
                    }
                    match insertion {
                        Insertion::Verbatim => {
                            out.extend(to_wide(value).iter().take_while(|&&c| c != 0));
                        }
                        Insertion::Argument => push_quoted(&mut out, value),
                        Insertion::WindowsTerminalArgument => {
                            push_quoted(&mut out, &escape_wt_delimiters(value));
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Returns the macro in the working-directory template that **actually expands to two or more
/// values** (#2395).
///
/// A working directory can receive only one path, so inserting several values into it gives a
/// nonexistent path joined by whitespace. The decision is made on **the number of values** rather
/// than `CommandMacro::is_multi_valued` because in a situation that falls to one value it is a
/// valid single path — a registration that "launches in the checked folder" can be written with it.
/// `$MF` is one when at most one item is checked, in each run of `per_item`, and on a launch from
/// the tree or a tab, and `$MO` is one when the opposite pane has at most one checked item (`$MO`
/// is not split by `per_item`).
///
/// It is public so that the pre-launch check (on the UI side) and the assembly
/// ([`working_dir_with`]) use **the same decision** (the same reason as
/// [`MacroValues::has_value`]).
pub fn working_dir_conflict(template: Option<&str>, values: &MacroValues) -> Option<CommandMacro> {
    // The handling of a blank field is aligned with the assembly side (`working_dir_with`).
    let template = template.filter(|t| !t.trim().is_empty())?;
    let tokens = crate::domain::user_command::parse_template(template);
    crate::domain::user_command::macros_used(&tokens)
        .into_iter()
        .find(|&command_macro| values.values(command_macro).len() > 1)
}

/// Expands the working-directory template (NUL-terminated). `None` if the template is empty.
fn working_dir_for(
    template: Option<&str>,
    values: &MacroValues,
) -> Result<Option<Vec<u16>>, UserCommandError> {
    working_dir_with(template, values, &|name| std::env::var_os(name))
}

fn working_dir_with(
    template: Option<&str>,
    values: &MacroValues,
    env: EnvLookup<'_>,
) -> Result<Option<Vec<u16>>, UserCommandError> {
    let Some(template) = template.filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };
    // Do not join several values with whitespace into one path (#2395). Even if a route that does
    // not pass the UI-side check appears, it will never launch with a nonexistent path.
    if let Some(command_macro) = working_dir_conflict(Some(template), values) {
        return Err(UserCommandError::MultiValuedWorkingDir(command_macro));
    }
    let tokens = crate::domain::user_command::parse_template(template);
    let mut expanded = expand_with(&tokens, values, Insertion::Verbatim, env)?;
    if expanded.is_empty() {
        return Ok(None);
    }
    expanded.push(0);
    Ok(Some(expanded))
}

/// Launches a registered external command.
///
/// It returns only whether the launch succeeded (it does not wait for exit). Failures such as the
/// executable not being found or values missing must be notified by the caller with a toast — if it
/// stayed unresponsive, there would be no way to notice a typo in the registered content.
pub fn run_user_command(
    program: &str,
    args_template: &str,
    working_dir_template: Option<&str>,
    values: &MacroValues,
) -> Result<(), UserCommandError> {
    let tokens = crate::domain::user_command::parse_template(args_template);
    let mut command_line = command_line_for(program, &tokens, values)?;
    let working_dir = working_dir_for(working_dir_template, values)?;

    match spawn_detached(
        &mut command_line,
        working_dir.as_deref(),
        // As with the viewer (#855), a GUI app is assumed, so `CREATE_NEW_CONSOLE` is not attached
        // (attaching it would show an empty console window on every launch).
        PROCESS_CREATION_FLAGS(0),
    ) {
        Ok(()) => {
            log::info!("run_user_command: launched {program}");
            Ok(())
        }
        Err(error) => {
            log::warn!("run_user_command: failed to launch {program} ({error})");
            Err(UserCommandError::LaunchFailed)
        }
    }
}

/// The reason it could not be launched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserCommandError {
    /// The value of a macro the template uses cannot be taken from the current state.
    Missing(CommandMacro),
    /// A working-directory macro expanded to several values (#2395). A working directory can
    /// receive only one.
    MultiValuedWorkingDir(CommandMacro),
    /// `CreateProcessW` failed (no executable, or a typo in the path).
    LaunchFailed,
}

impl From<MissingMacro> for UserCommandError {
    fn from(missing: MissingMacro) -> Self {
        UserCommandError::Missing(missing.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::user_command::parse_template;

    /// Converts a NUL-terminated command line back to a string for easy comparison.
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("valid UTF-16")
    }

    fn values() -> MacroValues {
        MacroValues {
            focused: Some(PathBuf::from(r"C:\work\a.txt")),
            current_dir: Some(PathBuf::from(r"C:\work")),
            marked: vec![
                PathBuf::from(r"C:\work\a.txt"),
                PathBuf::from(r"C:\work\b c.txt"),
            ],
            other_pane: Some(PathBuf::from(r"D:\backup")),
            ..Default::default()
        }
    }

    fn built(program: &str, template: &str) -> String {
        let tokens = parse_template(template);
        text(&command_line_for(program, &tokens, &values()).expect("the values are all there"))
    }

    /// The executable and macros are quoted, and the template's literals pass through as they are
    /// (#867).
    ///
    /// Dropping the quoting would split a path containing whitespace into several arguments (the
    /// external tool would open a "file that does not exist"), and conversely quoting even the
    /// literals would break the spelling of options such as `--diff=`.
    #[test]
    fn program_and_macro_values_are_quoted_but_literals_are_not() {
        // (description, executable, argument template, expected command line)
        let cases = [
            ("no-arg registration", "notepad.exe", "", r#""notepad.exe""#),
            (
                "an executable containing whitespace need not be enclosed by the user",
                r"C:\Program Files\Tool\tool.exe",
                "$F",
                r#""C:\Program Files\Tool\tool.exe" "C:\work\a.txt""#,
            ),
            (
                "if the user has enclosed it, it is not doubled",
                r#""C:\Program Files\Tool\tool.exe""#,
                "$F",
                r#""C:\Program Files\Tool\tool.exe" "C:\work\a.txt""#,
            ),
            (
                "an option literal is not quoted",
                "tool.exe",
                "--input $F --quiet",
                r#""tool.exe" --input "C:\work\a.txt" --quiet"#,
            ),
            (
                "for a value attached directly to an option, only the value is quoted",
                "tool.exe",
                "--input=$F",
                r#""tool.exe" --input="C:\work\a.txt""#,
            ),
            (
                "a two-pane diff tool",
                "diff.exe",
                "$D $O",
                r#""diff.exe" "C:\work" "D:\backup""#,
            ),
            (
                "a macro for the name only",
                "tool.exe",
                "$N",
                r#""tool.exe" "a.txt""#,
            ),
            (
                "checked items expand into as many arguments as the count",
                "tool.exe",
                "$MF",
                r#""tool.exe" "C:\work\a.txt" "C:\work\b c.txt""#,
            ),
        ];

        for (desc, program, template, expected) in cases {
            assert_eq!(built(program, template), expected, "{desc}");
        }
    }

    /// In the values split per checked item, only the item macros point to that single item
    /// (#1345).
    ///
    /// If even the places (`$D` / `$O`) were split, the working directory and the opposite pane of
    /// the second and later items would vanish, and **only a registration that also writes `$D`
    /// would run just the first item**. If the order were dropped, the sequence passed to the
    /// external tool would disagree with the mark order (the result changes for uses that number
    /// things sequentially).
    #[test]
    fn splitting_per_marked_item_moves_only_the_item_macros() {
        let split = values().per_marked_item();

        assert_eq!(split.len(), 2, "splits into as many as the checked count");
        for (index, (expected, values)) in [r"C:\work\a.txt", r"C:\work\b c.txt"]
            .iter()
            .zip(&split)
            .enumerate()
        {
            let expected = PathBuf::from(expected);
            assert_eq!(
                values.focused.as_ref(),
                Some(&expected),
                "$F of item {index}"
            );
            assert_eq!(values.marked, vec![expected], "$MF of item {index}");
            // The places are left as they are.
            assert_eq!(values.current_dir, Some(PathBuf::from(r"C:\work")));
            assert_eq!(values.other_pane, Some(PathBuf::from(r"D:\backup")));
        }

        // Pass through to the assembly of arguments, and check that they really become one command
        // line per item.
        let tokens = parse_template("$MF");
        let built: Vec<String> = split
            .iter()
            .map(|values| text(&command_line_for("tool.exe", &tokens, values).expect("has value")))
            .collect();
        assert_eq!(
            built,
            vec![
                r#""tool.exe" "C:\work\a.txt""#,
                r#""tool.exe" "C:\work\b c.txt""#,
            ]
        );
    }

    /// An explicit name (#1735) is carried over only to the item that name pointed to (#1345).
    ///
    /// If handed out unconditionally, the `$N` of every element is filled with the same name, and
    /// **the second and later items launch with another item's name**. Elements it was not carried
    /// over to fall to the default route of deriving from the path.
    #[test]
    fn an_explicit_name_follows_only_its_own_item() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            focused_name: Some(OsString::from("C:")),
            marked: vec![PathBuf::from(r"C:\"), PathBuf::from(r"C:\work\a.txt")],
            ..Default::default()
        };
        let split = values.per_marked_item();

        assert_eq!(split[0].focused_name.as_deref(), Some(OsStr::new("C:")));
        assert_eq!(
            split[1].focused_name, None,
            "not handed out to another item"
        );
        // The side it was not carried over to is derived from `file_name()`.
        assert_eq!(
            split[1].values(CommandMacro::Name),
            vec![OsString::from("a.txt")]
        );
        // The side it was carried over to outputs the name, which cannot be derived from the path,
        // as is.
        assert_eq!(
            split[0].values(CommandMacro::Name),
            vec![OsString::from("C:")]
        );
    }

    /// With nothing checked there is nothing to split into (#1345). This is a foothold so that the
    /// caller does not treat it as "launched zero times, success" — having no value for `$MF` is
    /// [`MissingMacro`], not a state of quietly doing nothing.
    #[test]
    fn splitting_an_empty_selection_yields_nothing() {
        let values = MacroValues {
            marked: Vec::new(),
            ..values()
        };
        assert!(values.per_marked_item().is_empty());
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$MF"), &values),
            Err(MissingMacro(CommandMacro::Marked))
        );
    }

    /// If a macro whose value cannot be obtained is used, it does not launch (#867).
    ///
    /// If filled with an empty string and launched, the external tool acts not on "missing
    /// arguments" but on **a different target** (often the current directory). It returns which one
    /// is missing, and the UI notifies accordingly.
    #[test]
    fn missing_values_stop_the_launch_and_name_the_macro() {
        let no_other_pane = MacroValues {
            other_pane: None,
            ..values()
        };
        assert_eq!(
            command_line_for("diff.exe", &parse_template("$D $O"), &no_other_pane),
            Err(MissingMacro(CommandMacro::OtherPane))
        );

        // A missing value for a macro that is not used is no obstacle.
        assert!(command_line_for("tool.exe", &parse_template("$D"), &no_other_pane).is_ok());

        let nothing_selected = MacroValues {
            focused: None,
            marked: Vec::new(),
            ..values()
        };
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$F"), &nothing_selected),
            Err(MissingMacro(CommandMacro::FullPath))
        );
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$MF"), &nothing_selected),
            Err(MissingMacro(CommandMacro::Marked))
        );
    }

    /// The working directory is **not quoted** (it is not a place interpreted as one argument).
    ///
    /// If quoted, the `"` becomes part of the directory name, and `CreateProcessW` fails with "no
    /// such directory" = the whole command does not launch.
    #[test]
    fn the_working_directory_is_expanded_without_quotes() {
        let values = MacroValues {
            current_dir: Some(PathBuf::from(r"C:\My Work")),
            ..values()
        };
        let dir = working_dir_for(Some("$D"), &values)
            .expect("the values are all there")
            .expect("there is a template");
        assert_eq!(text(&dir), r"C:\My Work");

        // Unset or blank means "not specified".
        assert_eq!(working_dir_for(None, &values), Ok(None));
        assert_eq!(working_dir_for(Some("   "), &values), Ok(None));
    }

    /// A working-directory macro also does not launch if it has no value.
    #[test]
    fn the_working_directory_reports_missing_values_too() {
        let no_other_pane = MacroValues {
            other_pane: None,
            ..values()
        };
        assert_eq!(
            working_dir_for(Some("$O"), &no_other_pane),
            Err(UserCommandError::Missing(CommandMacro::OtherPane))
        );
    }

    /// The working directory stops only when the macro **actually expanded to two or more**
    /// (#2395).
    ///
    /// Deciding by `is_multi_valued` would stop even a `$MF` with one checked item (a registration
    /// that launches in the checked folder). Conversely, dropping the check turns two items into a
    /// nonexistent path joined by whitespace.
    #[test]
    fn working_dir_conflict_only_when_values_actually_spread() {
        let two = values(); // marked has 2 items
        let one = MacroValues {
            marked: vec![PathBuf::from(r"C:\work\sub")],
            other_marked: vec![PathBuf::from(r"D:\backup\x")],
            ..values()
        };
        let other_two = MacroValues {
            other_marked: vec![PathBuf::from(r"D:\a"), PathBuf::from(r"D:\b")],
            ..one.clone()
        };
        // (description, template, values, expected)
        let cases = [
            ("2-item $MF", Some("$MF"), &two, Some(CommandMacro::Marked)),
            (
                "2-item $MF following a literal",
                Some(r"$MF\sub"),
                &two,
                Some(CommandMacro::Marked),
            ),
            (
                "$MO with 2 items",
                Some("$MO"),
                &other_two,
                Some(CommandMacro::OtherMarked),
            ),
            ("$MF with 1 item", Some("$MF"), &one, None),
            ("$MO with 1 item", Some("$MO"), &one, None),
            ("$D is a single value", Some("$D"), &two, None),
            ("no template", None, &two, None),
        ];
        for (desc, template, values, expected) in cases {
            assert_eq!(working_dir_conflict(template, values), expected, "{desc}");
        }
    }

    /// The assembly side also rejects multiple values without joining them (#2395). Even if a route
    /// that does not pass the UI check appears, this is the gatekeeper that keeps `CreateProcessW`
    /// from being called with a nonexistent path joined by whitespace.
    #[test]
    fn working_dir_with_rejects_multiple_values() {
        assert_eq!(
            working_dir_for(Some("$MF"), &values()),
            Err(UserCommandError::MultiValuedWorkingDir(
                CommandMacro::Marked
            ))
        );
        let one = MacroValues {
            marked: vec![PathBuf::from(r"C:\My Work")],
            ..values()
        };
        let dir = working_dir_for(Some("$MF"), &one)
            .expect("it can expand with 1 item")
            .expect("there is a template");
        assert_eq!(text(&dir), r"C:\My Work");
    }

    /// A file name that is not valid UTF-16 (a lone surrogate) is not lost either.
    ///
    /// A gatekeeper that the route does not go through `String`. If it did, the surrogate would be
    /// replaced with U+FFFD, and a **different file that does not exist** would be passed to the
    /// external tool (the launch happens, so it does not look like a failure).
    #[test]
    fn lone_surrogates_reach_the_command_line() {
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let values = MacroValues {
            focused: Some(PathBuf::from(OsString::from_wide(&raw))),
            ..Default::default()
        };

        let command_line = command_line_for("tool.exe", &parse_template("$F"), &values)
            .expect("values are all there");

        let mut expected: Vec<u16> = r#""tool.exe" ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.extend("\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        assert!(!command_line.contains(&0xFFFD));
    }

    /// Even when the target is a drive root (`C:\`), it goes through the quoting rules. `$N` has no
    /// name, so it has no value.
    ///
    /// **This pins that "a name cannot be derived from the path"**; it is not a rule that "`$N`
    /// cannot be used at a drive root". If the side that knows the name supplies it via
    /// [`MacroValues::focused_name`], that wins (#1735; the test below).
    #[test]
    fn drive_roots_have_no_name_but_still_expand_as_a_path() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$F"), &values).unwrap()),
            r#""tool.exe" "C:\\""#
        );
        assert_eq!(
            command_line_for("tool.exe", &parse_template("$N"), &values),
            Err(MissingMacro(CommandMacro::Name))
        );
    }

    /// An explicit name takes priority over `file_name()` (#1735).
    ///
    /// This is the route for the caller to rescue things like a tree drive root, which is valid as
    /// a target yet whose name cannot be derived from the path. Without it, a registration using
    /// `$N` would stop with "the value cannot be obtained" at drive nodes only.
    #[test]
    fn an_explicit_name_wins_over_the_path() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\")),
            focused_name: Some(OsString::from("C:")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$N"), &values).unwrap()),
            r#""tool.exe" "C:""#
        );

        // Even for a target that has a name, the explicit value wins (the supplying side can decide
        // in one place).
        let renamed = MacroValues {
            focused: Some(PathBuf::from(r"C:\work\a.txt")),
            focused_name: Some(OsString::from("表示名")),
            ..Default::default()
        };
        assert_eq!(
            text(&command_line_for("tool.exe", &parse_template("$N"), &renamed).unwrap()),
            r#""tool.exe" "表示名""#
        );
    }

    fn with_other() -> MacroValues {
        MacroValues {
            other_focused: Some(PathBuf::from(r"D:\backup\x y.tar.gz")),
            other_marked: vec![
                PathBuf::from(r"D:\backup\x y.tar.gz"),
                PathBuf::from(r"D:\backup\z.txt"),
            ],
            ..values()
        }
    }

    /// A world in which only the injected environment variable `X`→`VAL` is defined.
    fn fake_env(name: &str) -> Option<OsString> {
        (name == "X").then(|| OsString::from("VAL"))
    }

    /// Every macro value has its `;` escaped when the executable is `wt.exe`, and only then (#3243).
    /// Unescaped, `wt.exe` runs the part after it as a new tab's command line (measured: a folder
    /// named `x;charmap` started Character Map). `$I` counts too, because the dialog offers the
    /// cursor item's name.
    #[test]
    fn semicolons_in_values_are_escaped_only_for_windows_terminal() {
        let path = |name: &str| PathBuf::from(format!(r"C:\w\{name}"));
        let values = MacroValues {
            focused: Some(path("f;1")),
            current_dir: Some(path("d;2")),
            marked: vec![path("m;3"), path("m;4")],
            other_pane: Some(path("o;5")),
            other_focused: Some(path("x;6.txt")),
            other_marked: vec![path("p;7")],
            input: Some(OsString::from("i;8")),
            app_dir: Some(path("a;9")),
            ..Default::default()
        };
        let plain = concat!(
            r#""C:\w\f;1" "f;1" "C:\w\d;2" "C:\w\m;3" "C:\w\m;4" "C:\w\o;5" "#,
            r#""C:\w\x;6.txt" "x;6.txt" "x;6" "C:\w\p;7" "i;8" "C:\w\a;9""#,
        );
        let template = "$F $N $D $MF $O $OF $OC $OX $MO $I $~";

        assert_eq!(
            built_with_env("wt.exe", template, &values),
            format!(r#""wt.exe" {}"#, plain.replace(';', r"\;"))
        );
        assert_eq!(
            built_with_env("notepad.exe", template, &values),
            format!(r#""notepad.exe" {plain}"#)
        );
    }

    /// What the user wrote is not escaped, nor is the working directory, which is not a command
    /// line (#3243). The executable is judged after `%NAME%` is expanded.
    #[test]
    fn only_inserted_values_are_escaped_for_windows_terminal() {
        let values = MacroValues {
            current_dir: Some(PathBuf::from(r"C:\w\d;2")),
            ..Default::default()
        };
        let env = |name: &str| match name {
            "TERM" => Some(OsString::from("wt")),
            "LIST" => Some(OsString::from("a;b")),
            _ => None,
        };
        for program in ["%TERM%", "%TERM%.exe", r#""%TERM%""#] {
            let tokens = parse_template("-d $D ; nt %LIST%");
            let line = command_line_with(program, &tokens, &values, &env)
                .expect("the values are all there");
            let line = text(&line);
            assert!(line.ends_with(r#" -d "C:\w\d\;2" ; nt a;b"#), "{line}");
        }

        let dir = working_dir_with(Some("$D"), &values, &env)
            .expect("the values are all there")
            .expect("not empty");
        assert_eq!(text(&dir), r"C:\w\d;2");
    }

    fn built_with_env(program: &str, template: &str, values: &MacroValues) -> String {
        text(
            &command_line_with(program, &parse_template(template), values, &fake_env)
                .expect("the values are all there"),
        )
    }

    /// Opposite-pane macros expand from other_focused / other_marked (#1537).
    #[test]
    fn other_pane_macros_expand_to_the_other_pane_values() {
        let values = with_other();
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template("$OF $OC $OX $MO"), &values).unwrap()),
            r#""t.exe" "D:\backup\x y.tar.gz" "x y.tar.gz" "x y.tar" "D:\backup\x y.tar.gz" "D:\backup\z.txt""#
        );
    }

    /// `$OX` follows the same rule as `split_stem_ext` (#1537).
    #[test]
    fn other_stem_follows_split_stem_ext() {
        for name in [
            "a.txt",
            "archive.tar.gz",
            "noext",
            ".gitignore",
            "trailing.",
            "dir.d",
        ] {
            let values = MacroValues {
                other_focused: Some(PathBuf::from(format!(r"D:\{name}"))),
                ..Default::default()
            };
            assert_eq!(
                values.values(CommandMacro::OtherStem),
                vec![OsString::from(
                    crate::domain::file_name::split_stem_ext(name).0
                )],
                "{name}"
            );
        }
        let table = [
            ("a.txt", "a"),
            ("archive.tar.gz", "archive.tar"),
            ("noext", "noext"),
            (".gitignore", ".gitignore"),
            ("trailing.", "trailing."),
        ];
        for (name, stem) in table {
            assert_eq!(stem_of(OsStr::new(name)), OsString::from(stem), "{name}");
        }
    }

    /// Even for a name containing a lone surrogate, `$OX` neither drops nor replaces it.
    #[test]
    fn other_stem_keeps_lone_surrogates() {
        let raw = [0xD800, 0x002E, 0x0074];
        assert_eq!(
            stem_of(&OsString::from_wide(&raw)),
            OsString::from_wide(&[0xD800])
        );
    }

    #[test]
    fn missing_other_focus_blocks_launch() {
        let values = MacroValues {
            other_focused: None,
            other_marked: Vec::new(),
            ..values()
        };
        assert_eq!(
            command_line_for("t.exe", &parse_template("$OF"), &values),
            Err(MissingMacro(CommandMacro::OtherFullPath))
        );
        assert_eq!(
            command_line_for("t.exe", &parse_template("$MO"), &values),
            Err(MissingMacro(CommandMacro::OtherMarked))
        );
    }

    /// Empty input has no value (the external tool is not launched with an empty argument).
    #[test]
    fn empty_input_is_missing() {
        let empty = MacroValues {
            input: Some(OsString::new()),
            ..values()
        };
        assert_eq!(
            command_line_for("t.exe", &parse_template("$I"), &empty),
            Err(MissingMacro(CommandMacro::Input))
        );
        let some = MacroValues {
            input: Some(OsString::from("x y")),
            ..values()
        };
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template("$I"), &some).unwrap()),
            r#""t.exe" "x y""#
        );
    }

    #[test]
    fn app_dir_expands() {
        let values = MacroValues {
            app_dir: Some(PathBuf::from(r"C:\Program Files\NextFiler")),
            ..values()
        };
        assert_eq!(
            text(&command_line_for("t.exe", &parse_template(r"$~\tool.exe"), &values).unwrap()),
            r#""t.exe" "C:\Program Files\NextFiler"\tool.exe"#
        );
    }

    /// A literal `%X%` is expanded, and a `%X%` in an inserted path is not.
    #[test]
    fn env_vars_expand_in_literals_but_not_in_substituted_paths() {
        let values = MacroValues {
            focused: Some(PathBuf::from(r"C:\p\%X%.txt")),
            ..values()
        };
        assert_eq!(
            built_with_env("t.exe", "--a=%X% $F", &values),
            r#""t.exe" --a=VAL "C:\p\%X%.txt""#
        );
    }

    #[test]
    fn undefined_env_var_stays_literal() {
        assert_eq!(
            built_with_env("t.exe", "--a=%NOPE%", &values()),
            r#""t.exe" --a=%NOPE%"#
        );
    }

    #[test]
    fn env_vars_expand_in_program_and_working_dir() {
        let values = values();
        assert_eq!(
            built_with_env(r"%X%\tool.exe", "", &values),
            r#""VAL\tool.exe""#
        );
        assert_eq!(
            built_with_env(r#""%X%\tool.exe""#, "", &values),
            r#""VAL\tool.exe""#
        );
        let dir = working_dir_with(Some(r"%X%\w"), &values, &fake_env)
            .unwrap()
            .unwrap();
        assert_eq!(text(&dir), r"VAL\w");
    }

    #[test]
    fn per_marked_item_keeps_other_pane_and_input() {
        let values = MacroValues {
            input: Some(OsString::from("in")),
            app_dir: Some(PathBuf::from(r"C:\app")),
            ..with_other()
        };
        let split = values.per_marked_item();
        assert_eq!(split.len(), 2);
        for item in &split {
            assert_eq!(item.other_focused, values.other_focused);
            assert_eq!(item.other_marked, values.other_marked);
            assert_eq!(item.input, values.input);
            assert_eq!(item.app_dir, values.app_dir);
        }
    }
}
