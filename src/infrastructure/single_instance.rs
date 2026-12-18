//! Single-instancing + named-pipe IPC (Issue #487).
//!
//! Launches from an external app, the command line, or Explorer's "Send to" are consolidated into
//! the one existing process. While preventing a second launch, it opens / selects the passed paths
//! in the existing window or shows their properties. It provides on Windows an integration point
//! equivalent to Dolphin's `org.freedesktop.FileManager1`.
//!
//! - [`protocol`] — the command type [`IpcCommand`](protocol::IpcCommand) that is transported
//!   (JSON).
//! - [`pipe`] — the single-instance decision (`FILE_FLAG_FIRST_PIPE_INSTANCE`) and send / receive.
//! - [`exe_folder`] — one primary instance per executable folder across per-user data folders
//!   (#3418).

pub mod exe_folder;
pub mod pipe;
pub mod protocol;

pub use exe_folder::{ExeFolderClaim, claim_exe_folder};
pub use pipe::{Launch, PipeServer, pipe_name, settle};
pub use protocol::{IpcCommand, IpcHint};

use crate::domain::virtual_path::{VirtualPath, is_pseudo_root_path, unc_server_root};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::GetFullPathNameW;
use windows::core::PCWSTR;

/// Classifies the command-line arguments (the paths, excluding the executable name) into a single
/// [`IpcCommand`].
///
/// - With no paths, [`IpcCommand::Activate`] (second launch without arguments → bring the existing
///   window to the front).
/// - If all of them are "places that can be opened", [`IpcCommand::ShowFolders`] (open each folder
///   in a tab).
/// - If even one file is included, [`IpcCommand::ShowItems`] (open the parent and select).
///
/// The directory check is delegated to the `is_dir` closure so that this is a pure function and
/// testable (production passes [`std::path::Path::is_dir`]).
///
/// Pseudo paths such as `drives://` / `wsl://` (#1073), remote paths such as `https://` /
/// `sftp://`, and shell parsing names such as `shell:` / `::{GUID}` (#1078) have no local real
/// entity, so `is_dir` is always false for them (the decision is [`is_non_physical_arg`]). But
/// they are "places that can be opened", not "targets to open the parent of and select", so they go
/// to the `ShowFolders` side. If this is neglected, when they are passed together with real
/// directories, even the real directories fall into `ShowItems`.
///
/// A bare server UNC (`\\HOST`, a server's share list) is a place as well, recognized by its shape
/// ([`unc_server_root`]) before `is_dir` is asked (#3057).
///
/// A remote directory check cannot be known without communicating, so arguments that are not
/// physical paths are uniformly sent as "places that can be opened" regardless of kind. The
/// receiver settles a file among them (#3147): the first listing of such a tab asks the file
/// system on a worker and opens the parent with the file selected ([`arg_kind_unknown`]).
/// `NewWindow` is returned before any `is_dir`, so its tabs settle a file the same way for physical
/// arguments too ([`new_window_arg_kind_unknown`], #3153).
pub fn classify_paths<F>(paths: Vec<PathBuf>, is_dir: F) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    classify_paths_with(paths, is_dir, LaunchSwitches::default())
}

/// The startup switch that the sign-in autostart attaches (#2191). If the tray icon could be shown,
/// the first window is built hidden, and if an instance already exists, it does nothing and exits.
/// This is the **single source** for the `Run` value
/// ([`startup_registration::run_command_line`]) and [`split_switches`] — if they were written
/// separately, only the registration side would be renamed and the launch side would make a tab out
/// of it as a "place that cannot be opened".
///
/// [`startup_registration::run_command_line`]: crate::infrastructure::startup_registration::run_command_line
pub const TRAY_SWITCH: &str = "--tray";

/// The startup switches stripped from argv (#798). Arguments that are not paths are collected here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaunchSwitches {
    /// `--new-window` / `-n`: open in a new window instead of a tab of the existing window.
    pub new_window: bool,
    /// [`TRAY_SWITCH`]: start quietly in the tray-docked state (#2191).
    pub tray: bool,
}

/// Strips the switches from argv (excluding the executable name) and returns the rest.
///
/// **Run it before [`normalize_args`]** — otherwise `absolutize_arg` transforms `--new-window` into
/// the current-directory-relative path `C:\cwd\--new-window`, and without matching any later check
/// it becomes a tab as a "place that cannot be opened" (the same kind of accident as `shell:` in
/// #1078).
pub fn split_switches<I>(args: I) -> (LaunchSwitches, Vec<std::ffi::OsString>)
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut switches = LaunchSwitches::default();
    let mut rest = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some("--new-window") | Some("-n") => switches.new_window = true,
            Some(TRAY_SWITCH) => switches.tray = true,
            _ => rest.push(arg),
        }
    }
    (switches, rest)
}

/// The version of [`classify_paths`] with switches. If `new_window` is set, it returns
/// [`IpcCommand::NewWindow`] without waiting for the directory check (even with no paths it does
/// not become `Activate` — when told to "open a new window", it does not settle for just bringing a
/// window to the front).
pub fn classify_paths_with<F>(
    paths: Vec<PathBuf>,
    is_dir: F,
    switches: LaunchSwitches,
) -> IpcCommand
where
    F: Fn(&PathBuf) -> bool,
{
    if switches.new_window {
        return IpcCommand::NewWindow(paths);
    }
    if paths.is_empty() {
        return IpcCommand::Activate;
    }
    // A bare server UNC (`\\HOST`) is decided by its shape before `is_dir` (#3057): `is_dir` is
    // false for it even when the server is up (it is no directory), and asking would also run the
    // network reachability probe. Letting it fall to `ShowItems` opened `\` = the current drive.
    if paths
        .iter()
        .all(|p| is_non_physical_arg(p) || unc_server_root(p).is_some() || is_dir(p))
    {
        IpcCommand::ShowFolders(paths)
    } else {
        IpcCommand::ShowItems(paths)
    }
}

/// Fully qualifies one argument using the sending process's path-resolution state.
///
/// Letting a relative path flow downstream breaks two things (#1073):
///
/// - A relative file with no separator, like `Cargo.toml`, makes [`Path::parent`] return
///   `Some("")`, and [`show_items_target`] mistakes it for "no parent" and opens the file itself
///   (breaking the contract of [`IpcCommand::ShowItems`], which is to open the parent and select).
/// - A relative path forwarded from the second instance gets resolved against a different current
///   directory on the receiving side (the first instance). **Fully qualifying on the sending side**
///   is correct.
///
/// Resolution is left to `GetFullPathNameW` rather than done by our own concatenation. Windows
/// relative paths include not only current-directory-relative (`foo`) and root-relative (`\foo`)
/// but also **drive-relative (`X:foo` = based on the process-specific current directory of drive
/// X)**, and [`Path::join`] cannot resolve the last form and returns it as is. If that were
/// forwarded, it would be resolved against a different per-drive current directory on the receiving
/// side, and once passed to the later `normalize_path_buf` it would be interpreted as `X:\foo`
/// (based on the drive root) and deviate from what was originally specified. `GetFullPathNameW`
/// fully qualifies all three forms according to the process's path-resolution rules (pure lexical
/// plus current-directory resolution, without touching the file system).
///
/// Pseudo paths (`drives://` etc.) have `is_absolute()` false but are not real-entity paths, so
/// they pass through (rejected by [`needs_full_qualification`]). If resolution fails, the input is
/// returned as is.
pub fn absolutize_arg(path: PathBuf) -> PathBuf {
    if !needs_full_qualification(&path) {
        return path;
    }
    full_path_name(&path).unwrap_or(path)
}

/// Restores the path separators eaten by quoting and the **argument boundaries** (#1641). One
/// argument may split into several.
///
/// When a path **ending in a path separator is passed enclosed in quotes**, as in `nextfiler.exe
/// "C:\"`, `CommandLineToArgvW` (the interpretation rule of [`std::env::args_os`]) reads `\"` as
/// "the quote character itself". This is the same rule by which [`jump_list::quote_argument`]
/// doubles a trailing `\`, but it is **the side we cannot touch, since we are not the writer**.
///
/// [`jump_list::quote_argument`]: crate::infrastructure::jump_list
///
/// What breaks is not only the trailing separator. **The quote stays unclosed and drags in the next
/// argument**, so the arguments fuse into one together with the separator (measured on 2026-08-14
/// by feeding them directly to `CommandLineToArgvW`):
///
/// | Raw command line | Actual argv |
/// | --- | --- |
/// | `"C:\"` | `C:"` |
/// | `"C:\" "D:\data"` | `C:" D:\data` (1 argument) |
/// | `"C:\" "D:\" "E:\x"` | `C:" D:"` and `E:\x` |
/// | `"C:\My Dir\" "D:\x"` | `C:\My Dir" D:\x` (1 argument) |
///
/// So merely "putting back the trailing `"`" is not enough; **re-split at the position of each
/// `"`**. A `"` is the trace of what was originally `\` + an argument separator, so put `\` back on
/// each fragment and drop the following whitespace as the separator.
///
/// A `"` inside an argument is **uniquely determined** to be an error — Windows file names cannot
/// use `"`, so an argv element containing `"` can only be one that went through the conversion
/// above. A canonical remote URL also has no raw `"` in this position (it is percent-encoded).
/// Arguments that contain no `"` are not touched at all.
///
/// This must run **before [`absolutize_arg`]**. `C:"` looks "drive-relative", so if it were passed
/// to `GetFullPathNameW` first it would be resolved against the current directory and a
/// **completely different place** would open (in fact, the worktree's directory opened when `C:\`
/// was meant).
fn repair_shell_quoted_paths(path: PathBuf) -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    // The whitespace that `CommandLineToArgvW` regards as an argument separator (space and tab).
    const DELIMITERS: [u16; 2] = [b' ' as u16, b'\t' as u16];

    // We look at UTF-16 units because `to_string_lossy` collapses non-UTF-8 paths (#1563).
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !units.contains(&QUOTE) {
        return vec![path];
    }

    let pieces: Vec<&[u16]> = units.split(|unit| *unit == QUOTE).collect();
    let last = pieces.len() - 1;
    let mut out = Vec::with_capacity(pieces.len());
    for (index, piece) in pieces.iter().enumerate() {
        // In a fused argument, the original separator (whitespace) remains **right after** a `"`.
        // That is the only place it is safe to drop — **the leading fragment lies before the first
        // `"`, i.e. it is the original path itself**, so leading whitespace is part of the file
        // name (Windows can create names with leading whitespace). Trimming uniformly here would
        // turn `" foo\"` into `foo\` and open a different place (PR#1642 review).
        let piece = if index == 0 {
            &piece[..]
        } else {
            let start = piece
                .iter()
                .position(|unit| !DELIMITERS.contains(unit))
                .unwrap_or(piece.len());
            &piece[start..]
        };
        if piece.is_empty() {
            continue;
        }
        let mut restored = piece.to_vec();
        // There is no `"` after the last fragment, i.e. its separator was not eaten, so `\` is not
        // put back.
        if index != last {
            restored.push(BACKSLASH);
        }
        out.push(PathBuf::from(OsString::from_wide(&restored)));
    }
    out
}

/// Whether an argv / IPC argument has a form that is "not a local physical path".
///
/// Scheme-prefixed ones (`https://` / `sftp://` / `wsl://` …; decided by [`is_pseudo_root_path`])
/// and shell parsing names (`shell:` / `::{GUID}`) qualify.
///
/// **This set must agree in three places** (PR#1083 review P2):
///
/// - [`needs_full_qualification`] — what must not go through the current-directory-based
///   resolution meant for physical paths.
/// - [`virtual_path_from_arg`] — what [`VirtualPath::from_string`] is made to resolve.
/// - [`classify_paths`] — what cannot be decided by the local `is_dir()` and is steered to "places
///   that can be opened".
///
/// If they drift apart, the preprocessing transforms the argument into a physical path and the
/// later check misses. In fact `shell:Desktop` has `is_pseudo_root_path` false (it contains no
/// `://`), so it was passed to `GetFullPathNameW`, became `C:\<cwd>\shell:Desktop`, and only then
/// reached [`virtual_path_from_arg`].
fn is_non_physical_arg(path: &Path) -> bool {
    is_pseudo_root_path(path)
        || path
            .to_str()
            .is_some_and(VirtualPath::is_shell_parsing_name)
}

/// Trims whitespace around an argument, **but only when the trimmed result has a form that is "not
/// a local physical path"** (#1894).
///
/// Depending on how it is quoted, whitespace can remain inside an argument (feeding `app.exe "
/// https://host/x"` to `CommandLineToArgvW` makes `" https://host/x"` a single argument as is —
/// measured on 2026-08-29). If it stays, [`is_pseudo_root_path`] reads the leading `" https"` as
/// not starting with a letter and returns false, and the URL passes through
/// [`needs_full_qualification`] and falls into `GetFullPathNameW`. The result is `C:\<cwd>\
/// https:\host\x`, a **local path that does not exist**, which reaches the user as "Not found" (the
/// same kind as PR#1083 review P2, where `shell:Desktop` fell into the same hole).
///
/// **It is not trimmed uniformly.** That would break the contract that
/// [`repair_shell_quoted_paths`] states explicitly — leading whitespace is part of a file name, and
/// dropping it turns `" foo\"` into `foo\` and opens a different place (PR#1642 review). Deciding
/// whether to trim by [`is_non_physical_arg`] saves only URLs and shell parsing names while leaving
/// physical paths completely untouched, and the decision rule stays a single one.
///
/// This is intentionally different from the address bar / destination dialog side
/// (`trim_location_input`), which trims uniformly. That one is the entry that receives strings a
/// person types or pastes, while this one is the entry that receives the arguments the shell
/// passes.
fn trim_non_physical_arg(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    let trimmed = s.trim();
    if trimmed.len() != s.len() && is_non_physical_arg(Path::new(trimmed)) {
        PathBuf::from(trimmed)
    } else {
        path
    }
}

/// Whether the path is one that [`absolutize_arg`] should pass to `GetFullPathNameW`.
///
/// On Windows, [`Path::is_absolute`] means "has a prefix + a root (i.e. fully qualified)", so
/// `X:foo` / `\foo` give `true` here (resolution needed). Things that are not physical paths
/// ([`is_non_physical_arg`]) would break if joined with the current directory, so they pass
/// through.
pub fn needs_full_qualification(path: &Path) -> bool {
    !path.is_absolute() && !is_non_physical_arg(path)
}

/// Fully qualifies a path with `GetFullPathNameW`. `None` on failure.
fn full_path_name(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide is already null-terminated. The first call gets the required length and we
    // allocate, and the second call writes (the same two-step call as GetLongPathNameW in
    // `transfer::match_key`).
    unsafe {
        let len = GetFullPathNameW(PCWSTR(wide.as_ptr()), None, None);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = GetFullPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf), None);
        if written == 0 || written as usize >= buf.len() {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &buf[..written as usize],
        )))
    }
}

/// Converts one path received via argv / IPC into a [`VirtualPath`].
///
/// [`IpcCommand`] uses [`PathBuf`] as its transport form, but the content is not necessarily a
/// local physical path. Scheme-prefixed strings such as `https://…` (SharePoint / OneDrive /
/// Dropbox), `gdrive://`, `sftp://`, and `search://` also come in through the same entry. If these
/// were wrapped unconditionally with [`VirtualPath::from_physical`], the `LocalFileSystem`
/// forbidden-character check would see the `:` and reject them as "invalid file name" (#1078. The
/// address-bar route works because it goes through [`VirtualPath::from_string`]).
///
/// Only what is not a physical path ([`is_non_physical_arg`]) is resolved by `from_string`, and the
/// rest is wrapped as a physical path. Local paths are deliberately not passed through
/// `from_string` so that a non-UTF-8 path, for which [`Path::to_str`] is `None`, is carried as a
/// [`PathBuf`] instead of being collapsed by [`Path::to_string_lossy`]. Windows file names forbid
/// `:`, so a physical path never strays into this branch.
///
/// The physical-path side cannot simply pass through `from_physical` either. An **archive-internal
/// path** such as `C:\work\src.zip\Report.txt`, left as `Physical`, would fall to `LocalFileSystem`
/// and fail by enumerating the archive file as a directory, so the archive component is resolved by
/// [`VirtualPath::from_physical_resolving_archives`] (#1199).
///
/// The check "is that component really an archive file" (`is_archive_file`) is **passed in by the
/// caller**. It needs an existence check of the physical path and a kind lookup of the entry inside
/// the archive, and both are file-system-side knowledge that is not held here (production uses
/// `Navigator::is_archive_file`). Deciding by extension alone would misjudge a directory named
/// `foo.zip` or an `assets.zip/` directory inside a ZIP, and **a place that can be opened from the
/// listing would become unopenable only from argv**.
pub fn virtual_path_from_arg<F>(path: &Path, is_archive_file: F) -> VirtualPath
where
    F: Fn(&VirtualPath) -> bool,
{
    match path.to_str() {
        Some(s) if is_non_physical_arg(path) => VirtualPath::from_string(s),
        _ => VirtualPath::from_physical_resolving_archives(path.to_path_buf(), is_archive_file),
    }
}

/// Whether an [`IpcCommand::ShowFolders`] argument, opened as `vpath`, may still name a file, so the
/// first listing of its tab has to ask the file system (#3147).
///
/// That is every argument [`classify_paths_with`] put on the `ShowFolders` side **without asking
/// `is_dir`** — the ones [`is_non_physical_arg`] accepts. It is decided from the argument, not from
/// the `VirtualPath` variant: a `file://` URL is non-physical here but becomes
/// [`VirtualPath::Physical`] in [`virtual_path_from_arg`], and a physical argument that did pass
/// `is_dir` is known to be a folder. Two non-physical forms are locations by construction and are
/// left out: pseudo roots (`drives://`, `cloud://` …, `Physical` with a scheme) and searches.
///
/// The `--new-window` sibling is [`new_window_arg_kind_unknown`], which also covers physical
/// arguments.
pub fn arg_kind_unknown(path: &Path, vpath: &VirtualPath) -> bool {
    is_non_physical_arg(path) && new_window_arg_kind_unknown(path, vpath)
}

/// Whether a `--new-window` argument, opened as `vpath`, may still name a file, so the first
/// listing of its tab has to ask the file system (#3153).
///
/// [`classify_paths_with`] returns `NewWindow` before any `is_dir`, so unlike [`arg_kind_unknown`]
/// (`ShowFolders`, #3147) **physical arguments are included**. Left out are the locations by
/// construction: a bare server UNC (`\\HOST`, [`unc_server_root`]), searches, and pseudo roots
/// (`Physical` with a scheme).
pub fn new_window_arg_kind_unknown(path: &Path, vpath: &VirtualPath) -> bool {
    unc_server_root(path).is_none()
        && !matches!(vpath, VirtualPath::Search { .. })
        && !matches!(vpath, VirtualPath::Physical(p) if is_pseudo_root_path(p))
}

/// Decides, for one [`IpcCommand::ShowItems`] entry, the "place to open" and the "item name to
/// select after opening".
///
/// If there is a parent, it opens the parent and selects the target. If there is no parent (a drive
/// root, a pseudo root, a service root, etc.), it opens the path itself.
///
/// How to walk the hierarchy depends on the result of [`virtual_path_from_arg`]:
///
/// - [`VirtualPath::Physical`] (local physical paths and pseudo roots) takes the parent in a
///   [`Path`]-based way. [`Path::parent`] returns **`Some("")`** for `"drives://"` or `"foo"` (a
///   relative name without a separator). Passing that straight to navigation opens a tab with an
///   empty path, the tab name becomes an empty string, `DrawTextW` is called with an empty slice,
///   and the whole process went down (#1073). An empty parent is treated as "no parent" and the
///   path itself is opened. Real-entity paths are made absolute at the entry by [`absolutize_arg`],
///   so only pseudo roots and drive roots reach here with an empty parent (a relative file brings
///   the current directory as its parent).
/// - Scheme-prefixed variants are left to the per-scheme hierarchy rules of [`VirtualPath::parent`]
///   / [`VirtualPath::file_name`] (#1078). Passing a URL with no path part, like `https://host`,
///   through [`Path::parent`] breaks it into `https:`, so these must not be handled as a `Path`.
///   The same reason keeps pseudo roots from flowing through the same route: `sharepoint-root://`
///   would turn into the parent `cloud://` + the selection name `sharepoint-root:` (the `Physical`
///   branch above catches it).
/// - [`VirtualPath::Archive`] (#1199) also goes into the same scheme-prefixed branch. An
///   archive-internal path is assembled into `Archive` by `virtual_path_from_arg`, so
///   `VirtualPath::parent()` returns the parent inside the archive (the archive root if
///   `internal_path` is empty), giving the same place and the same selection state as entering from
///   the listing and selecting that item. Handling it with `Path::parent()` would open the archive
///   file itself as a physical directory (the symptom of this Issue).
/// - Only [`VirtualPath::Search`] is an exception and is always opened as is. A search result is a
///   "place", not an item to select, and what `file_name()` returns is the search-condition string.
pub fn show_items_target<F>(path: &Path, is_archive_file: F) -> (VirtualPath, Option<String>)
where
    F: Fn(&VirtualPath) -> bool,
{
    match virtual_path_from_arg(path, is_archive_file) {
        // A bare server UNC (`\\HOST`) is a root location, like a drive root (#3057).
        // `Path::parent()` returns `\` for it, which would open the root of the current drive and
        // look for an item named `HOST` there.
        VirtualPath::Physical(physical) if unc_server_root(&physical).is_some() => {
            (VirtualPath::from_physical(physical), None)
        }
        VirtualPath::Physical(physical) => {
            // Fold the borrow from `parent()` here (because the no-parent branch moves physical).
            let parent = physical
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf);
            match parent {
                Some(parent) => {
                    let file_name = physical
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (VirtualPath::from_physical(parent), Some(file_name))
                }
                None => (VirtualPath::from_physical(physical), None),
            }
        }
        // A search result is a "place", not an "item". `parent()` is the search-origin folder and
        // `file_name()` is the search-condition string (`SearchQuery::to_omnibar_text`), so letting
        // it flow into the branch below would open the search origin and try to select an item
        // named after the search term.
        search @ VirtualPath::Search { .. } => (search, None),
        // Scheme-prefixed. Only when both a parent and a name are obtained does it "open the parent
        // and select".
        other => match (other.parent(), other.file_name()) {
            (Some(parent), Some(name)) => (parent, Some(name)),
            _ => (other, None),
        },
    }
}

/// **Consumes `--new-window` into the first window** from the first instance's own startup
/// arguments (#798).
///
/// `--new-window` is a specification to "add a window to an existing instance", and if none is
/// running there is nothing to add to. If the default startup window were built as is and then
/// [`IpcCommand::NewWindow`] were posted, one launch would open two windows. The return value is
/// `(the paths the first window opens, the remaining command)` — if there are paths, they are used
/// for the first window's tab list and the command falls to `Activate` (does nothing). A
/// `--new-window` without paths is the same as one default window. Other commands are unchanged.
pub fn consume_new_window_for_first_instance(
    command: IpcCommand,
) -> (Option<Vec<PathBuf>>, IpcCommand) {
    match command {
        IpcCommand::NewWindow(paths) if paths.is_empty() => (None, IpcCommand::Activate),
        IpcCommand::NewWindow(paths) => (Some(paths), IpcCommand::Activate),
        other => (None, other),
    }
}

/// The command the second instance forwards to the existing instance. With `None`, it finishes
/// without sending anything.
///
/// A launch with only [`TRAY_SWITCH`] (no paths) is not forwarded (#2191) — the sign-in autostart
/// does not pull the window of an already running (or simultaneously started) instance to the
/// front. A launch accompanied by paths is forwarded as usual even if `--tray` is attached (a place
/// it was told to open is opened).
pub fn command_to_forward(command: IpcCommand, switches: LaunchSwitches) -> Option<IpcCommand> {
    match command {
        IpcCommand::Activate if switches.tray => None,
        other => Some(other),
    }
}

/// Whether to build the first instance's first window hidden (#2191).
///
/// Even with `--tray` attached, **it is not hidden unless the tray icon is actually shown** —
/// deciding by the config's `tray = true` would create a window with no way to bring it back when
/// `Shell_NotifyIconW(NIM_ADD)` fails right after sign-in (the same rule as #1441, "tie whether
/// docking is allowed to the actual existence of the icon"). In that case it falls to the safe side
/// of a normal startup.
///
/// `first_window_has_paths` is whether [`consume_new_window_for_first_instance`] consumed paths
/// into the first window's tab list. `--tray -n C:\foo` falls to `Activate` on this route and does
/// not pass through the IPC bring-to-front, so hiding it would leave the window holding the place
/// it was told to open from ever appearing — if there is a place to open, it is not hidden.
pub fn first_window_starts_hidden(
    switches: LaunchSwitches,
    tray_icon_shown: bool,
    first_window_has_paths: bool,
) -> bool {
    switches.tray && tray_icon_shown && !first_window_has_paths
}

/// Classifies the command-line arguments, excluding the executable name, into an [`IpcCommand`]
/// (for production). It also returns the stripped switches — `--tray` changes not the
/// classification but the form of startup (whether to hide, whether to forward). The third value
/// is the hosts found unreachable during classification, deduplicated case-insensitively (#3055):
/// a second instance hands them to the first instance so it does not probe them again.
pub fn command_from_args() -> (IpcCommand, LaunchSwitches, Vec<String>) {
    let (switches, args) = split_switches(std::env::args_os().skip(1));
    let (command, hosts) = classify_args_with(
        normalize_args(args),
        switches,
        crate::infrastructure::network_path::is_network_path,
        crate::infrastructure::network_reachability::unreachable_host,
        Path::is_dir,
    );
    (command, switches, hosts)
}

/// The testable body of [`command_from_args`]. `unreachable_host` is asked only for network paths
/// (the decision and the host name come from one resolution); a `Some(host)` is recorded and
/// treated as `Reachability::Unreachable` by [`arg_is_dir`].
///
/// A network argument with an archive-extension component is asked **whatever the command**
/// (#3171). The receiving window decides whether that component is an archive file, on its UI
/// thread, and it skips the lookup only for a host already known to be unreachable
/// (`LocalSchemeProvider::is_archive_file`). `--new-window` never reaches [`arg_is_dir`], and
/// `ShowItems` stops asking at the first file, so without this the receiving window would spend
/// the probe budget itself — on a running window, as a stall. Asked here, a second instance pays
/// the budget and hands the verdict over with the other hosts. A network argument without such a
/// component is not asked for `--new-window`: its listing already checks on the worker.
fn classify_args_with(
    paths: Vec<PathBuf>,
    switches: LaunchSwitches,
    is_network: impl Fn(&Path) -> bool,
    unreachable_host: impl Fn(&Path) -> Option<String>,
    is_dir: impl Fn(&Path) -> bool,
) -> (IpcCommand, Vec<String>) {
    use crate::infrastructure::network_reachability::Reachability;
    let hosts = std::cell::RefCell::new(Vec::<String>::new());
    let check = |p: &Path| match unreachable_host(p) {
        Some(host) => {
            let mut hosts = hosts.borrow_mut();
            // An empty host (the mapping came off mid-probe) carries nothing to seed.
            if !host.is_empty() && !hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
                hosts.push(host);
            }
            Reachability::Unreachable
        }
        None => Reachability::Unknown,
    };
    // Selected by the physical path the receiver will look at, not by the spelling: a `file://`
    // URL is not a network path as written, but `virtual_path_from_arg` turns
    // `file://host/share/a.zip` into the UNC `\\host\share\a.zip` on the receiving side (PR#3178
    // review).
    for path in &paths {
        let VirtualPath::Physical(physical) = virtual_path_from_arg(path, |_| false) else {
            continue;
        };
        if is_network(&physical) && has_archive_component(&physical) {
            check(&physical);
        }
    }
    let command = classify_paths_with(
        paths,
        |p| arg_is_dir(p, is_network(p), check, &is_dir),
        switches,
    );
    (command, hosts.into_inner())
}

/// Whether any component of `path` has an archive extension — the components the receiving side
/// asks the file system about ([`VirtualPath::from_physical_resolving_archives`] cuts off by
/// extension first).
fn has_archive_component(path: &Path) -> bool {
    path.components().any(|c| {
        crate::domain::archive_provider::is_archive_extension(&c.as_os_str().to_string_lossy())
    })
}

/// Whether to treat an argv path as a folder (#1376).
///
/// `is_dir()` is not called on an unreachable network path (it blocks for about 21 seconds). It is
/// **treated as a folder**, so the later asynchronous enumeration fails immediately with
/// `NetworkUnreachable` and shows a toast. Reachable or unknown ones ask the real entity as before.
/// Reachability is not checked for local paths.
fn arg_is_dir(
    path: &Path,
    is_network: bool,
    check: impl FnOnce(&Path) -> crate::infrastructure::network_reachability::Reachability,
    is_dir: impl FnOnce(&Path) -> bool,
) -> bool {
    use crate::infrastructure::network_reachability::Reachability;
    if is_network && check(path) == Reachability::Unreachable {
        return true;
    }
    is_dir(path)
}

/// Normalizes argv (excluding the executable name) into a path list that can be put in an
/// [`IpcCommand`].
///
/// The order is a requirement:
///
/// 1. [`repair_shell_quoted_paths`] — restores the path separators and argument boundaries eaten by
///    quoting. **One argument may split into several**, so this goes before the later one-to-one
///    conversions.
/// 2. [`trim_non_physical_arg`] — trims the whitespace around URLs / shell parsing names. It comes
///    **after** the re-split (it decides per fragment) and **before** making paths absolute (if the
///    whitespace stayed, a URL would fall into `GetFullPathNameW`).
/// 3. [`absolutize_arg`] — aligns everything to fully qualified paths (both when launching in this
///    process and when forwarding to the first instance, it has to be resolved at this point on the
///    sending side).
///
/// The argv entry is closed into this single function so as to **prevent anyone from creating a
/// route that passes through only one of them**.
pub fn normalize_args<I>(args: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    args.into_iter()
        .map(PathBuf::from)
        .flat_map(repair_shell_quoted_paths)
        .map(trim_non_physical_arg)
        .map(absolutize_arg)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A predicate for cases unrelated to archives (it regards nothing as an archive). Tests that
    /// verify the behavior from before #1199 as is pass this.
    fn no_archives(_: &VirtualPath) -> bool {
        false
    }

    /// Hosts found unreachable are collected (deduplicated case-insensitively) and the command is
    /// classified as before; the host lookup never runs for a non-network path (#3055).
    #[test]
    fn classify_collects_unreachable_hosts() {
        let paths = vec![
            PathBuf::from(r"\\srv\a"),
            PathBuf::from(r"\\SRV\b"),
            PathBuf::from(r"\\ok\c"),
            PathBuf::from(r"\\other\e"),
            PathBuf::from(r"C:\local"),
        ];
        let (cmd, hosts) = classify_args_with(
            paths.clone(),
            LaunchSwitches::default(),
            |p| p.to_string_lossy().starts_with(r"\\"),
            |p| {
                let s = p.to_string_lossy().to_string();
                assert!(
                    s.starts_with(r"\\"),
                    "host lookup for a non-network path: {s}"
                );
                let host = s
                    .trim_start_matches('\\')
                    .split('\\')
                    .next()
                    .unwrap()
                    .to_string();
                matches!(host.to_ascii_lowercase().as_str(), "srv" | "other").then_some(host)
            },
            |p| p.to_string_lossy().starts_with("C:") || p.to_string_lossy().contains(r"\\ok\"),
        );
        assert_eq!(hosts, vec!["srv".to_string(), "other".to_string()]);
        assert_eq!(cmd, IpcCommand::ShowFolders(paths));

        // A reachable/unknown network arg that is not a directory still makes ShowItems.
        let (cmd, hosts) = classify_args_with(
            vec![PathBuf::from(r"\\ok\f.txt")],
            LaunchSwitches::default(),
            |_| true,
            |_| None,
            |_| false,
        );
        assert!(hosts.is_empty());
        assert!(matches!(cmd, IpcCommand::ShowItems(_)));
    }

    /// A network argument with an archive component is asked about whatever the command, so a
    /// running window that receives it finds the verdict cached instead of probing on its UI
    /// thread (#3171): `--new-window` never asks `is_dir`, and `ShowItems` stops at the first file.
    /// Other arguments of `--new-window` are not asked — their listing checks on the worker.
    ///
    /// Fails when: the archive pre-check in `classify_args_with` is removed (`h1` / `h2` are
    /// missing), it asks every network argument (`plain` is asked), or it selects by the spelling
    /// instead of the physical path the receiver looks at (`h3` of the `file://` URL is missing).
    #[test]
    fn classify_probes_network_archive_arguments() {
        let host_of = |p: &Path| {
            p.to_string_lossy()
                .trim_start_matches('\\')
                .split('\\')
                .next()
                .unwrap()
                .to_string()
        };
        let asked = std::cell::RefCell::new(Vec::<String>::new());
        let lookup = |p: &Path| {
            asked.borrow_mut().push(host_of(p));
            Some(host_of(p))
        };
        let is_network = |p: &Path| p.to_string_lossy().starts_with(r"\\");

        let (cmd, hosts) = classify_args_with(
            vec![
                PathBuf::from(r"\\h1\share\a.zip"),
                PathBuf::from(r"\\plain\share\dir"),
                PathBuf::from(r"C:\work\b.zip"),
            ],
            LaunchSwitches {
                new_window: true,
                ..Default::default()
            },
            is_network,
            lookup,
            |_| panic!("--new-window never asks is_dir"),
        );
        assert!(matches!(cmd, IpcCommand::NewWindow(_)));
        assert_eq!(hosts, vec!["h1".to_string()]);
        assert_eq!(*asked.borrow(), vec!["h1".to_string()]);

        // `ShowItems`: the first argument is a file, so `all` stops before the second one.
        asked.borrow_mut().clear();
        let (cmd, hosts) = classify_args_with(
            vec![
                PathBuf::from(r"C:\work\notes.txt"),
                PathBuf::from(r"\\h2\share\a.zip\y.txt"),
            ],
            LaunchSwitches::default(),
            is_network,
            lookup,
            |_| false,
        );
        assert!(matches!(cmd, IpcCommand::ShowItems(_)));
        assert_eq!(hosts, vec!["h2".to_string()]);
        assert_eq!(*asked.borrow(), vec!["h2".to_string()]);

        // A `file://` URL is asked about as the UNC the receiver turns it into (PR#3178 review).
        asked.borrow_mut().clear();
        let (_, hosts) = classify_args_with(
            vec![PathBuf::from("file://h3/share/a.zip")],
            LaunchSwitches {
                new_window: true,
                ..Default::default()
            },
            is_network,
            lookup,
            |_| panic!("--new-window never asks is_dir"),
        );
        assert_eq!(hosts, vec!["h3".to_string()]);
    }

    /// An unreachable network argument is treated as a folder without touching `is_dir`.
    #[test]
    fn unreachable_network_arg_is_treated_as_folder() {
        use crate::infrastructure::network_reachability::Reachability as R;
        let p = Path::new(r"\\srv\share\f.txt");
        assert!(arg_is_dir(
            p,
            true,
            |_| R::Unreachable,
            |_| panic!("is_dir was called although the path is unreachable")
        ));
        assert!(!arg_is_dir(p, true, |_| R::Reachable, |_| false));
        assert!(arg_is_dir(p, true, |_| R::Unknown, |_| true));
        assert!(!arg_is_dir(p, true, |_| R::Unknown, |_| false));
        // Reachability is not checked for local paths.
        assert!(arg_is_dir(
            Path::new(r"C:\x"),
            false,
            |_| panic!("check was called"),
            |_| true
        ));
    }

    #[test]
    fn empty_args_is_activate() {
        assert_eq!(classify_paths(vec![], |_| false), IpcCommand::Activate);
    }

    #[test]
    fn all_dirs_is_show_folders() {
        let paths = vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")];
        assert_eq!(
            classify_paths(paths.clone(), |_| true),
            IpcCommand::ShowFolders(paths)
        );
    }

    /// `--new-window` is not a path (#798). If it flowed into `normalize_args`, `absolutize_arg`
    /// would transform it into a current-directory-relative path, so it is stripped before that.
    #[test]
    fn new_window_switch_is_not_a_path() {
        use std::ffi::OsString;
        let (switches, rest) = split_switches(vec![
            OsString::from("--new-window"),
            OsString::from(r"C:\a"),
        ]);
        assert!(switches.new_window);
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);
        // The short spelling is the same. The position can be anywhere.
        let (switches, rest) = split_switches(vec![OsString::from(r"C:\a"), OsString::from("-n")]);
        assert!(switches.new_window);
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);
        // Without a switch, nothing is stripped.
        let (switches, rest) = split_switches(vec![OsString::from(r"C:\a")]);
        assert_eq!(switches, LaunchSwitches::default());
        assert_eq!(rest, vec![OsString::from(r"C:\a")]);

        // Classification: if the switch is set, it is `NewWindow` even with files mixed in (it does
        // not open the parent and select).
        let paths = vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\a\f.txt")];
        assert_eq!(
            classify_paths_with(paths.clone(), |_| false, switches_new_window()),
            IpcCommand::NewWindow(paths)
        );
    }

    fn switches_new_window() -> LaunchSwitches {
        LaunchSwitches {
            new_window: true,
            ..LaunchSwitches::default()
        }
    }

    fn switches_tray() -> LaunchSwitches {
        LaunchSwitches {
            tray: true,
            ..LaunchSwitches::default()
        }
    }

    /// `--tray` is not a path (#2191). If it stayed in `rest`, `normalize_args` would transform it
    /// into `C:\cwd\--tray` and it would become a tab for a "place that cannot be opened" (the same
    /// kind as `--new-window`).
    #[test]
    fn split_switches_strips_tray() {
        use std::ffi::OsString;
        let (switches, rest) =
            split_switches(vec![OsString::from("--tray"), OsString::from(r"C:")]);
        assert_eq!(switches, switches_tray());
        assert_eq!(rest, vec![OsString::from(r"C:")]);
        // If both are attached, both are set.
        let (switches, rest) = split_switches(vec![OsString::from("--tray"), OsString::from("-n")]);
        assert!(switches.tray && switches.new_window);
        assert!(rest.is_empty());
        // The constant and the string that is stripped have not drifted apart (the single source of
        // the `Run` value).
        assert_eq!(TRAY_SWITCH, "--tray");
    }

    /// A launch with only `--tray` sends nothing to the existing instance (does not bring it to the
    /// front). A launch accompanied by paths and an `Activate` without the switch are forwarded as
    /// before.
    #[test]
    fn tray_only_launch_is_not_forwarded_to_existing_instance() {
        assert_eq!(
            command_to_forward(IpcCommand::Activate, switches_tray()),
            None
        );
        assert_eq!(
            command_to_forward(IpcCommand::Activate, LaunchSwitches::default()),
            Some(IpcCommand::Activate)
        );
        let show = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\b")]);
        assert_eq!(
            command_to_forward(show.clone(), switches_tray()),
            Some(show)
        );
    }

    /// It hides only when `--tray` is given, **the icon is actually shown**, and **there is no
    /// place to open**. Hiding without the icon shown makes a window with no way to bring it back,
    /// hiding without the switch makes a normal startup invisible, and hiding with `--tray -n
    /// C:\foo` keeps the window holding the place it was told to open from appearing.
    #[test]
    fn first_window_hides_only_when_the_tray_icon_is_shown_and_nothing_to_open() {
        assert!(first_window_starts_hidden(switches_tray(), true, false));
        assert!(!first_window_starts_hidden(switches_tray(), false, false));
        assert!(!first_window_starts_hidden(switches_tray(), true, true));
        assert!(!first_window_starts_hidden(
            LaunchSwitches::default(),
            true,
            false
        ));
        assert!(!first_window_starts_hidden(
            LaunchSwitches::default(),
            false,
            false
        ));
    }

    /// When `--new-window <paths>` is run with nothing already running, it starts with **one window
    /// of the paths**, not two windows (a default window + a window of the paths). It fails when
    /// the route is reverted to posting `NewWindow` after building the first window.
    #[test]
    fn first_instance_consumes_new_window_into_the_first_window() {
        let paths = vec![PathBuf::from(r"C:\a")];
        assert_eq!(
            consume_new_window_for_first_instance(IpcCommand::NewWindow(paths.clone())),
            (Some(paths), IpcCommand::Activate)
        );
        // Without paths it is the same as one default window (Activate does nothing on the first
        // launch).
        assert_eq!(
            consume_new_window_for_first_instance(IpcCommand::NewWindow(vec![])),
            (None, IpcCommand::Activate)
        );
        // Other commands pass through unchanged (the default window is built and then opened as
        // tabs).
        let show = IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\b")]);
        assert_eq!(
            consume_new_window_for_first_instance(show.clone()),
            (None, show)
        );
    }

    /// A `--new-window` without paths is an empty `NewWindow`, not `Activate` (bring to front) —
    /// when told to "open a new window", it does not settle for just bringing a window to the
    /// front.
    #[test]
    fn new_window_without_paths_is_new_window_empty() {
        assert_eq!(
            classify_paths_with(vec![], |_| false, switches_new_window()),
            IpcCommand::NewWindow(vec![])
        );
        // Empty without the switch is Activate as before.
        assert_eq!(
            classify_paths_with(vec![], |_| false, LaunchSwitches::default()),
            IpcCommand::Activate
        );
    }

    #[test]
    fn any_file_is_show_items() {
        let dir = PathBuf::from(r"C:\dir");
        let file = PathBuf::from(r"C:\dir\f.txt");
        let paths = vec![dir.clone(), file.clone()];
        // A check that returns true only for dir and false for file.
        let cmd = classify_paths(paths.clone(), move |p| *p == dir);
        assert_eq!(cmd, IpcCommand::ShowItems(paths));
    }

    #[test]
    fn single_file_is_show_items() {
        let file = PathBuf::from(r"C:\dir\f.txt");
        assert_eq!(
            classify_paths(vec![file.clone()], |_| false),
            IpcCommand::ShowItems(vec![file])
        );
    }

    /// A pseudo root alone. It has no real entity so `is_dir` is false, but it is treated as a
    /// "place that can be opened" (#1073).
    #[test]
    fn pseudo_root_is_show_folders() {
        for p in ["drives://", "wsl://", "cloud://", "pinned://"] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );
        }
    }

    /// A mix of a real directory and a pseudo root. The real directory must not be dragged along by
    /// the pseudo root and fall into `ShowItems` (#1073).
    #[test]
    fn dir_and_pseudo_root_mix_is_show_folders() {
        let dir = PathBuf::from(r"C:\dir");
        let pseudo = PathBuf::from("wsl://");
        let paths = vec![dir.clone(), pseudo];
        let cmd = classify_paths(paths.clone(), move |p| *p == dir);
        assert_eq!(cmd, IpcCommand::ShowFolders(paths));
    }

    /// If a file is mixed in, it is `ShowItems` as before.
    #[test]
    fn pseudo_root_with_file_is_show_items() {
        let paths = vec![PathBuf::from("drives://"), PathBuf::from(r"C:\dir\f.txt")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }

    /// `C://Windows` is a physical path of a drive letter + a double slash. It is not treated as a
    /// pseudo root.
    #[test]
    fn drive_letter_double_slash_is_not_pseudo_root() {
        let paths = vec![PathBuf::from("C://Windows")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }

    #[test]
    fn show_items_target_opens_parent_and_selects_file() {
        let (open, name) = show_items_target(Path::new(r"C:\dir\f.txt"), no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\dir")));
        assert_eq!(name.as_deref(), Some("f.txt"));
    }

    /// The form for which `Path::parent()` returns `Some("")`. It does not navigate to an empty
    /// path and opens the path itself (#1073).
    #[test]
    fn show_items_target_treats_empty_parent_as_none() {
        for p in ["drives://", "wsl://", "foo"] {
            let (open, name) = show_items_target(Path::new(p), no_archives);
            assert_eq!(
                open,
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should open itself"
            );
            assert_eq!(name, None, "{p} should not select anything");
        }
    }

    /// Among pseudo roots, those for which `VirtualPath::parent()` returns a parent
    /// (`sharepoint-root://` → `cloud://`) also open themselves as a "place that can be opened" on
    /// the argv route (#1078). If they flowed into the same branch as the scheme-prefixed variants,
    /// it would open the parent `cloud://` and try to select the broken name `sharepoint-root:`.
    #[test]
    fn show_items_target_pseudo_root_with_section_parent_opens_itself() {
        for p in ["sharepoint-root://", "onedrive-root://", "cloud://"] {
            let (open, name) = show_items_target(Path::new(p), no_archives);
            assert_eq!(
                open,
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should open itself"
            );
            assert_eq!(name, None, "{p} should not select anything");
        }
    }

    /// For a drive root, `Path::parent()` is `None`. It is opened as is, as before.
    #[test]
    fn show_items_target_drive_root_opens_itself() {
        let (open, name) = show_items_target(Path::new(r"C:\"), no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\")));
        assert_eq!(name, None);
    }

    /// A scheme-prefixed path decides its parent by the hierarchy of `VirtualPath` itself (#1078).
    /// A SharePoint item opens the parent URL under the library and selects by the name obtained by
    /// decoding the last segment.
    #[test]
    fn show_items_target_sharepoint_item_opens_parent_and_selects() {
        let (open, name) = show_items_target(
            Path::new(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/Q1.xlsx",
            ),
            no_archives,
        );
        assert_eq!(
            open,
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
                    .to_string(),
            }
        );
        assert_eq!(name.as_deref(), Some("Q1.xlsx"));
    }

    /// For a SharePoint library root, `parent()` is `None`. It is opened as is (no selection).
    #[test]
    fn show_items_target_sharepoint_library_root_opens_itself() {
        let url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        let (open, name) = show_items_target(Path::new(url), no_archives);
        assert_eq!(
            open,
            VirtualPath::SharePoint {
                url: url.to_string()
            }
        );
        assert_eq!(name, None);
    }

    /// `search://` is a "place", so it is opened as is without descending to the parent (the
    /// search-origin folder). What `file_name()` returns is the search-condition string, so using
    /// it as the selection name would go looking for an item named after the search term.
    #[test]
    fn show_items_target_search_opens_itself() {
        let (open, name) =
            show_items_target(Path::new("search://file:///C:/dir?q=foo"), no_archives);
        assert!(
            matches!(open, VirtualPath::Search { .. }),
            "a search result opens itself: {open:?}"
        );
        assert_eq!(name, None);
    }

    /// The `ShowFolders` arguments whose kind is unknown are exactly the ones put there without
    /// `is_dir` — decided by the argument, so a `file://` URL (which becomes `Physical`) is
    /// included, and pseudo roots and searches are not (#3147).
    ///
    /// Fails when: the decision goes by the `VirtualPath` variant (a `file://` file is opened as a
    /// folder again), or a pseudo root / search pays a lookup it cannot answer.
    #[test]
    fn arg_kind_unknown_covers_arguments_not_checked_by_is_dir() {
        let unknown = |arg: &str| {
            let path = Path::new(arg);
            arg_kind_unknown(path, &virtual_path_from_arg(path, no_archives))
        };
        for arg in [
            "sftp://user@host:22/srv/data/f.txt",
            "wpd://A208SH/Internal/Download/f.txt",
            "gdrive://root/abc:Folder/def:f.txt",
            "file:///C:/data/a.txt",
            "shell:Desktop",
        ] {
            assert!(unknown(arg), "{arg} must be asked");
        }
        for arg in [
            r"C:\data",
            r"\\HOST",
            "drives://",
            "cloud://",
            "search://file:///C:/dir?q=foo",
        ] {
            assert!(!unknown(arg), "{arg} must not be asked");
        }
    }

    /// `--new-window` asks the file system for every argument that is not a location by
    /// construction — physical ones too, because `NewWindow` is returned before any `is_dir`
    /// (#3153).
    ///
    /// Fails when: physical arguments are excluded (the `ShowFolders` predicate reused, so
    /// `--new-window C:\data\a.txt` opens the file as a folder again), or a pseudo root / search /
    /// server UNC pays a lookup it cannot answer.
    #[test]
    fn new_window_arg_kind_unknown_includes_physical_arguments() {
        let unknown = |arg: &str| {
            let path = Path::new(arg);
            new_window_arg_kind_unknown(path, &virtual_path_from_arg(path, no_archives))
        };
        for arg in [
            r"C:\data\a.txt",
            r"C:\data",
            "sftp://user@host:22/srv/data/f.txt",
            "file:///C:/data/a.txt",
            "shell:Desktop",
        ] {
            assert!(unknown(arg), "{arg} must be asked");
        }
        // A SharePoint document can be passed as well, so a SharePoint argument is asked too; its
        // first listing is then a `Settle` and registers the library like a plain launch argument
        // does (the decision taken in #3153 over PR#3131's `Replace`).
        let sharepoint = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";
        assert!(
            matches!(
                virtual_path_from_arg(Path::new(sharepoint), no_archives),
                VirtualPath::SharePoint { .. }
            ),
            "precondition: the URL is read as SharePoint"
        );
        assert!(unknown(sharepoint), "a SharePoint argument must be asked");
        for arg in [
            r"\\HOST",
            "drives://",
            "cloud://",
            "search://file:///C:/dir?q=foo",
        ] {
            assert!(!unknown(arg), "{arg} must not be asked");
        }
    }

    /// SFTP likewise takes its parent from the POSIX hierarchy. Passing it through `Path::parent()`
    /// turns the separator into `\` and makes it something else, so this is a regression test that
    /// scheme-prefixed paths must not be handled as a `Path`.
    #[test]
    fn show_items_target_sftp_opens_parent_and_selects() {
        let (open, name) =
            show_items_target(Path::new("sftp://user@host:22/srv/data/f.txt"), no_archives);
        assert_eq!(
            open,
            VirtualPath::Sftp {
                host: "host".to_string(),
                port: 22,
                user: "user".to_string(),
                path: "/srv/data".to_string(),
            }
        );
        assert_eq!(name.as_deref(), Some("f.txt"));
    }

    /// The decision of what to resolve. Windows relative paths come in three forms
    /// (current-directory-relative, root-relative, drive-relative), and `Path::is_absolute()`
    /// returns false for all of them (i.e. all need resolution).
    #[test]
    fn needs_full_qualification_covers_all_relative_forms() {
        for p in ["Cargo.toml", r"src\domain", r"\foo", r"X:foo", "."] {
            assert!(
                needs_full_qualification(Path::new(p)),
                "{p} should be resolved"
            );
        }
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "drives://",
            "wsl://",
            "cloud://",
            // A shell parsing name contains no `://`, so `is_pseudo_root_path` cannot catch it
            // (PR#1083 review P2).
            "shell:Desktop",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            assert!(
                !needs_full_qualification(Path::new(p)),
                "{p} should be passed through"
            );
        }
    }

    /// A relative file with no separator is fully qualified against the current directory, and the
    /// parent (the current directory) is opened and the file selected (#1073 review finding).
    /// Without full qualification, `Path::parent()` would be `Some("")` and `show_items_target`
    /// would mistake it for "no parent" and open the file itself.
    #[test]
    fn relative_file_is_qualified_then_opens_parent() {
        let cwd = std::env::current_dir().expect("cwd");
        let abs = absolutize_arg(PathBuf::from("Cargo.toml"));
        assert_eq!(abs, cwd.join("Cargo.toml"));

        let (open, name) = show_items_target(&abs, no_archives);
        assert_eq!(open, VirtualPath::from_physical(cwd));
        assert_eq!(name.as_deref(), Some("Cargo.toml"));
    }

    /// The same for a relative subdirectory.
    #[test]
    fn relative_subdir_is_qualified() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            absolutize_arg(PathBuf::from(r"src\domain")),
            cwd.join(r"src\domain")
        );
    }

    /// **A drive-relative path (`X:foo`) is also fully qualified** (#1073 review finding P2).
    /// `Path::join` cannot resolve this form and returns it as is, so when forwarded it could be
    /// resolved against a different per-drive current directory on the receiving side. In an
    /// environment where no current directory is set for drive X, it is based on the drive root.
    #[test]
    fn drive_relative_is_fully_qualified() {
        let resolved = absolutize_arg(PathBuf::from(r"X:foo"));
        assert!(
            resolved.is_absolute(),
            "must not be left drive-relative: {resolved:?}"
        );
        assert!(
            resolved
                .to_string_lossy()
                .to_uppercase()
                .starts_with(r"X:\"),
            "the specified drive does not change: {resolved:?}"
        );
        assert!(
            resolved.ends_with("foo"),
            "the last element is preserved: {resolved:?}"
        );
    }

    /// A root-relative path (`\foo`) inherits the current drive.
    #[test]
    fn root_relative_inherits_current_drive() {
        let cwd = std::env::current_dir().expect("cwd");
        let prefix = cwd.components().next().expect("prefix");
        let mut expected = PathBuf::from(prefix.as_os_str());
        expected.push(r"\");
        expected.push("foo");
        assert_eq!(absolutize_arg(PathBuf::from(r"\foo")), expected);
    }

    /// A pseudo path is not resolved even though `is_absolute()` is false (joining it with the
    /// current directory would break it).
    #[test]
    fn pseudo_root_is_not_qualified() {
        for p in ["drives://", "wsl://", "cloud://"] {
            assert_eq!(absolutize_arg(PathBuf::from(p)), PathBuf::from(p));
        }
    }

    /// An argv shell parsing name (`shell:` / `::{GUID}`) must not be made absolute (PR#1083 review
    /// P2). Passing it to `GetFullPathNameW` transforms it into a current-directory-based physical
    /// path, and by the time it reaches [`virtual_path_from_arg`],
    /// [`VirtualPath::is_shell_parsing_name`] is false and it is no longer resolved to `Shell` (an
    /// inconsistency where the shell branch works only for direct IPC specification, which does not
    /// go through `absolutize_arg`).
    #[test]
    fn shell_parsing_name_arg_survives_absolutize() {
        for p in [
            "shell:Desktop",
            "shell:MyComputerFolder",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ] {
            let abs = absolutize_arg(PathBuf::from(p));
            assert_eq!(abs, PathBuf::from(p), "{p} must not be made absolute");
            assert!(
                matches!(
                    virtual_path_from_arg(&abs, no_archives),
                    VirtualPath::Shell(_)
                ),
                "{p} should be resolved to Shell: {:?}",
                virtual_path_from_arg(&abs, no_archives)
            );
        }
    }

    /// Splits a raw command line with the **real `CommandLineToArgvW`** (what underlies
    /// `std::env::args_os`), excluding the executable name.
    ///
    /// If we copied the splitting rules ourselves, the test **would be green even if our
    /// understanding of how it breaks were wrong**. The actual breakage is not only "a trailing `"`
    /// remains" but also "the quote stays unclosed and drags in the next argument", and the latter
    /// did not come out of transcription (PR#1642 review finding). If the OS does the splitting,
    /// the test fails along with that misreading.
    fn tokenize_command_line(command_line: &str) -> Vec<std::ffi::OsString> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::UI::Shell::CommandLineToArgvW;

        let wide: Vec<u16> = command_line
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut count = 0i32;
        // SAFETY: `wide` is already NUL-terminated. The returned array holds `count` valid
        // NUL-terminated strings.
        unsafe {
            let argv = CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count);
            assert!(!argv.is_null(), "CommandLineToArgvW failed");
            (1..count as usize)
                .map(|i| {
                    let arg = *argv.add(i);
                    let mut len = 0usize;
                    while *arg.0.add(len) != 0 {
                        len += 1;
                    }
                    OsString::from_wide(std::slice::from_raw_parts(arg.0, len))
                })
                .collect()
        }
    }

    /// Passes the result of [`tokenize_command_line`] through [`normalize_args`] (restoration +
    /// full qualification).
    fn paths_from_command_line(command_line: &str) -> Vec<PathBuf> {
        normalize_args(tokenize_command_line(command_line))
    }

    /// **Restores the path separators eaten by quoting and the argument boundaries** (#1641).
    ///
    /// The sender (a shell verb registration, etc.) does not escape when substituting `%1`, so if a
    /// path ending in a separator is enclosed in quotes, `\"` is read as "the quote character
    /// itself". Without restoring, `C:"` looks "drive-relative", and `GetFullPathNameW` resolves it
    /// against the current directory and opens a **completely different place** (the very symptom
    /// hit on a real machine).
    #[test]
    fn quoted_trailing_separators_survive_tokenization() {
        // One argument. Only the trailing separator is eaten.
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\""#),
            vec![PathBuf::from(r"C:\")]
        );
        // **Two arguments fuse into one** (the quote stays unclosed and drags in the next). The
        // boundary is restored too.
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\" "D:\data""#),
            vec![PathBuf::from(r"C:\"), PathBuf::from(r"D:\data")]
        );
        // The form where the fusion chains.
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\" "D:\" "E:\x""#),
            vec![
                PathBuf::from(r"C:\"),
                PathBuf::from(r"D:\"),
                PathBuf::from(r"E:\x")
            ]
        );
        // The boundary is not mistaken even for a path containing whitespace (the separator is
        // right after the eaten `"`).
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\My Dir\" "D:\x""#),
            vec![PathBuf::from(r"C:\My Dir\"), PathBuf::from(r"D:\x")]
        );
        // The root of a UNC share.
        assert_eq!(
            paths_from_command_line(r#"app.exe "\\server\share\""#),
            vec![PathBuf::from(r"\\server\share\")]
        );
    }

    /// The command line the Explorer verb registers (#1398), with the shell's unescaped
    /// substitution applied, reaches the clicked folder. Ties the registered form to this side:
    /// quoting the parameter makes a drive root arrive as `C:"`, which only the restoration above
    /// turns back into `C:\`.
    #[test]
    fn shell_written_command_lines_reach_the_folder() {
        use crate::infrastructure::explorer_verb::command_line;

        for (argument, clicked) in [
            ("%1", r"C:\Program Files\NextFiler"),
            ("%1", r"C:\"),
            ("%V", r"D:\my data\"),
            ("%1", r"\\server\share\"),
        ] {
            // The shell substitutes the path as it is, without escaping anything.
            let line = command_line(r"C:\Apps\next filer\nextfiler.exe", argument)
                .replace(argument, clicked);
            assert_eq!(
                paths_from_command_line(&line),
                vec![PathBuf::from(clicked)],
                "{line}"
            );
        }
    }

    /// Splits a raw command line with the real `CommandLineToArgvW` and returns the result of
    /// passing through **the restoration only**.
    ///
    /// Unlike [`paths_from_command_line`], it does not pass through [`absolutize_arg`], so it can
    /// be compared as relative paths without depending on the current directory.
    fn repaired_from_command_line(command_line: &str) -> Vec<PathBuf> {
        tokenize_command_line(command_line)
            .into_iter()
            .map(PathBuf::from)
            .flat_map(repair_shell_quoted_paths)
            .collect()
    }

    /// **The whitespace of the leading fragment is not dropped** (PR#1642 review finding).
    ///
    /// The separator whitespace remains only in fragments **after** an eaten `"`, while the leading
    /// fragment lies before the first `"` — that is, it is the original path itself. Windows can
    /// create names with leading whitespace, so trimming here would turn ` foo` into `foo` and open
    /// a **different place**.
    #[test]
    fn a_leading_space_in_the_first_piece_is_part_of_the_name() {
        assert_eq!(
            repaired_from_command_line("app.exe \" foo\\\""),
            vec![PathBuf::from(" foo\\")]
        );
        // Even when fused, only the leading fragment is preserved (from the second one on, the
        // separator is dropped).
        assert_eq!(
            repaired_from_command_line("app.exe \" foo\\\" \"C:\\x\""),
            vec![PathBuf::from(" foo\\"), PathBuf::from(r"C:\x")]
        );
    }

    /// Well-formed arguments pass through. The contract is that **arguments containing no `"` are
    /// not touched at all**.
    #[test]
    fn well_formed_arguments_are_untouched() {
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\a" "C:\b""#),
            vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")]
        );
        assert_eq!(
            paths_from_command_line(r#"app.exe "C:\My Documents\report.txt""#),
            vec![PathBuf::from(r"C:\My Documents\report.txt")]
        );
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "gdrive://root",
            "shell:Desktop",
        ] {
            assert_eq!(
                repair_shell_quoted_paths(PathBuf::from(p)),
                vec![PathBuf::from(p)],
                "{p}"
            );
        }
    }

    /// The restored drive root is treated as a "place that can be opened". Only when it is
    /// connected this far does `nextfiler.exe "C:\"` open the drive root (restoring alone can still
    /// fail further along, at classification).
    #[test]
    fn repaired_drive_root_opens_itself() {
        let repaired = paths_from_command_line(r#"app.exe "C:\""#);
        assert_eq!(
            classify_paths(repaired.clone(), |p| p.as_path() == Path::new(r"C:\")),
            IpcCommand::ShowFolders(vec![PathBuf::from(r"C:\")])
        );
        let (open, name) = show_items_target(&repaired[0], no_archives);
        assert_eq!(open, VirtualPath::from_physical(PathBuf::from(r"C:\")));
        assert_eq!(name, None);
    }

    /// Already fully qualified absolute paths and UNC paths are left as they are.
    #[test]
    fn absolute_and_unc_are_unchanged() {
        for p in [r"C:\Windows\notepad.exe", r"\\server\share\f.txt"] {
            assert_eq!(absolutize_arg(PathBuf::from(p)), PathBuf::from(p));
        }
    }

    /// **A URL / shell parsing name padded with whitespace can be opened from argv** (#1894).
    ///
    /// If the whitespace stays, [`is_pseudo_root_path`] returns false, and the URL passes through
    /// [`needs_full_qualification`], falls into `GetFullPathNameW`, and turns into the nonexistent
    /// local path `C:\<cwd>\ https:\host\x`. **That the whitespace lands in argv at all** is first
    /// confirmed with the real `CommandLineToArgvW` before measuring (some senders trim the
    /// argument when formatting, so a measurement on the sender side is not substituted for one on
    /// the argv side).
    #[test]
    fn a_url_padded_with_whitespace_survives_argv() {
        // Reachability. When enclosed in quotes, the leading whitespace survives the split and
        // arrives as part of one argument.
        assert_eq!(
            tokenize_command_line("app.exe \" https://www.dropbox.com/login\""),
            vec![std::ffi::OsString::from(" https://www.dropbox.com/login")],
            "if the leading whitespace does not land in argv, the hole on this route is unreachable"
        );

        // Whitespace is trimmed when the trimmed result is a URL / pseudo root / shell parsing
        // name. It does not go through absolutization, and the spelling reaches
        // `VirtualPath::from_string` as is.
        for (command_line, expected) in [
            (
                "app.exe \" https://www.dropbox.com/login\"",
                "https://www.dropbox.com/login",
            ),
            (
                "app.exe \"https://example.com/docs \"",
                "https://example.com/docs",
            ),
            ("app.exe \" home://\"", "home://"),
            ("app.exe \"\tcloud://\t\"", "cloud://"),
            ("app.exe \" gdrive://root\"", "gdrive://root"),
            ("app.exe \" shell:Desktop\"", "shell:Desktop"),
        ] {
            assert_eq!(
                paths_from_command_line(command_line),
                vec![PathBuf::from(expected)],
                "the whitespace must be trimmed and the spelling delivered: {command_line}"
            );
        }

        // **Physical paths are not touched.** This does not break the contract of
        // [`repair_shell_quoted_paths`] that leading whitespace is part of the file name (PR#1642
        // review).
        for p in [" foo\\", " report.txt", r"C:\dir\ foo", " C:\\dir"] {
            assert_eq!(
                trim_non_physical_arg(PathBuf::from(p)),
                PathBuf::from(p),
                "whitespace in a physical path must not be trimmed: {p:?}"
            );
        }
    }

    /// A scheme-prefixed argument is resolved to the expected variant (#1078). Because this was
    /// fixed to `from_physical`, the `LocalFileSystem` forbidden-character check saw the `:` and
    /// rejected it as "invalid file name".
    #[test]
    fn virtual_path_from_arg_resolves_schemes() {
        /// Extracts only the variant name (the field contents are already tested on the parser side
        /// of each scheme).
        fn variant(v: &VirtualPath) -> &'static str {
            match v {
                VirtualPath::Physical(_) => "Physical",
                VirtualPath::Archive { .. } => "Archive",
                VirtualPath::Shell(_) => "Shell",
                VirtualPath::GoogleDrive { .. } => "GoogleDrive",
                VirtualPath::Box { .. } => "Box",
                VirtualPath::PCloud { .. } => "PCloud",
                VirtualPath::SharePoint { .. } => "SharePoint",
                VirtualPath::OneDrive { .. } => "OneDrive",
                VirtualPath::Dropbox { .. } => "Dropbox",
                VirtualPath::Sftp { .. } => "Sftp",
                VirtualPath::Ftp { .. } => "Ftp",
                VirtualPath::WebDav { .. } => "WebDav",
                VirtualPath::S3 { .. } => "S3",
                VirtualPath::Seafile { .. } => "Seafile",
                VirtualPath::Mega { .. } => "Mega",
                VirtualPath::Wpd { .. } => "Wpd",
                VirtualPath::Search { .. } => "Search",
                VirtualPath::TagQuery { .. } => "TagQuery",
            }
        }

        let cases = [
            (
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
                "SharePoint",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/user/Documents",
                "OneDrive",
            ),
            ("https://www.dropbox.com/home/Docs", "Dropbox"),
            ("gdrive://root", "GoogleDrive"),
            ("box://0", "Box"),
            ("pcloud://d0", "PCloud"),
            ("sftp://user@host:22/srv", "Sftp"),
            ("ftp://host/pub", "Ftp"),
            ("ftps://host/pub", "Ftp"),
            ("webdav://host/dav", "WebDav"),
            ("davs://host/dav", "WebDav"),
            ("search://file:///C:/dir?q=foo", "Search"),
            // Tag aggregation (#1318). Only one with an id is this variant, and the heading
            // `tag://` is Physical (`virtual_path_from_arg_keeps_physical_paths` pins it as a
            // pair).
            ("tag://t1", "TagQuery"),
            ("archive://C:/a.zip!/dir", "Archive"),
            ("shell://Desktop", "Shell"),
            ("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "Shell"),
        ];
        for (input, expected) in cases {
            let vpath = virtual_path_from_arg(Path::new(input), no_archives);
            assert_eq!(
                variant(&vpath),
                expected,
                "resolution of {input}: {vpath:?}"
            );
        }
    }

    /// An argument without a scheme stays `Physical` as before. Pseudo roots are also dropped to
    /// `Physical` by `from_string`, so the result looks the same here (a check that a local path
    /// containing `\` is not reinterpreted as a URL).
    #[test]
    fn virtual_path_from_arg_keeps_physical_paths() {
        for p in [
            r"C:\Windows\notepad.exe",
            r"\\server\share\f.txt",
            "C://Windows",
            "drives://",
            "wsl://",
            // The tag **heading**. It has no id so it does not become `TagQuery`; it is a pseudo
            // root like `pinned://`.
            "tag://",
            r"\\wsl.localhost\Ubuntu\home",
        ] {
            assert_eq!(
                virtual_path_from_arg(Path::new(p), no_archives),
                VirtualPath::from_physical(PathBuf::from(p)),
                "{p} should stay Physical"
            );
        }
    }

    /// For a remote path `is_dir` is always false, but it goes to `ShowFolders` as a "place that
    /// can be opened" (#1078. If it fell into `ShowItems`, it would try to open the parent and
    /// select).
    #[test]
    fn remote_scheme_paths_are_show_folders() {
        for p in [
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            "gdrive://root",
            "sftp://user@host:22/srv",
            "davs://host/dav",
        ] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );
        }
    }

    /// A shell parsing name is also a "place that can be opened" (PR#1083 review P2). It also
    /// checks that, when mixed with a real directory, the real directory is not dropped into
    /// `ShowItems`.
    #[test]
    fn shell_parsing_name_args_are_show_folders() {
        for p in ["shell:Desktop", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"] {
            let paths = vec![PathBuf::from(p)];
            assert_eq!(
                classify_paths(paths.clone(), |_| false),
                IpcCommand::ShowFolders(paths),
                "{p} should be ShowFolders"
            );

            let dir = PathBuf::from(r"C:\dir");
            let mixed = vec![dir.clone(), PathBuf::from(p)];
            assert_eq!(
                classify_paths(mixed.clone(), move |q| *q == dir),
                IpcCommand::ShowFolders(mixed),
                "a mix of {p} and a real directory must not fall into ShowItems"
            );
        }
    }

    // ─── Archive-internal paths (#1199) ─────────────────────────────────────────
    // The splitting rule itself is covered by the test of
    // `VirtualPath::from_physical_resolving_archives` (domain, pure through predicate injection),
    // and the real-entity decision by the test of `FileSystemRouter::is_archive_file`
    // (application). What is checked here is **the wiring of this layer** — that the conversion
    // passes the predicate through as is, and that `show_items_target` returns the same place and
    // the same selection state as when entering from the listing.

    /// A predicate that, in place of the production one (via the router), decides only physical
    /// paths by their real entity. Tests in this layer build only a one-level archive, so this goes
    /// through the same branch as production.
    fn physical_archive_probe(vpath: &VirtualPath) -> bool {
        matches!(vpath, VirtualPath::Physical(p) if p.is_file())
    }

    /// An archive-internal path is resolved to `Archive`. If it stayed `Physical`,
    /// `LocalFileSystem` would enumerate the archive as a directory and hit
    /// `ERROR_DIRECTORY_INVALID`.
    #[test]
    fn virtual_path_from_arg_resolves_archive_internal_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("src.zip");
        std::fs::write(&archive, b"").expect("create archive file");

        assert_eq!(
            virtual_path_from_arg(&archive.join("Report.txt"), physical_archive_probe),
            VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::from_physical(archive)),
                internal_path: PathBuf::from("Report.txt"),
            }
        );
    }

    /// The destination `ShowItems` resolves to is **the same place** as when entering from the
    /// listing with Enter (`VirtualPath::enter_archive`). The selection name is the entry name
    /// inside the archive.
    #[test]
    fn show_items_target_opens_archive_root_and_selects_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("src.zip");
        std::fs::write(&archive, b"").expect("create archive file");

        let (open, name) = show_items_target(&archive.join("Report.txt"), physical_archive_probe);
        assert_eq!(
            open,
            VirtualPath::enter_archive(
                &VirtualPath::from_physical(dir.path().to_path_buf()),
                archive,
            ),
            "should open the same archive root as when entering from the listing"
        );
        assert_eq!(name.as_deref(), Some("Report.txt"));
    }

    /// **A directory with the same extension as an archive stays a physical directory, as before**.
    /// Deciding by extension alone would make `foo.zip\bar.txt`, which could be opened until now,
    /// unopenable.
    #[test]
    fn archive_like_directory_stays_physical() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bundle = dir.path().join("bundle.zip");
        std::fs::create_dir(&bundle).expect("create directory named like an archive");
        let file = bundle.join("Report.txt");

        assert_eq!(
            virtual_path_from_arg(&file, physical_archive_probe),
            VirtualPath::from_physical(file.clone())
        );
        let (open, name) = show_items_target(&file, physical_archive_probe);
        assert_eq!(open, VirtualPath::from_physical(bundle));
        assert_eq!(name.as_deref(), Some("Report.txt"));
    }

    /// Classification is as before. An archive-internal path has no local real entity and
    /// `is_dir()` is false, so it goes to `ShowItems` (open the parent and select) — this is the
    /// correct behavior for both files and directories inside the archive, so there is no need to
    /// move it to the [`is_non_physical_arg`] side.
    #[test]
    fn archive_internal_path_is_show_items() {
        let paths = vec![PathBuf::from(r"C:\work\src.zip\Report.txt")];
        assert_eq!(
            classify_paths(paths.clone(), |_| false),
            IpcCommand::ShowItems(paths)
        );
    }

    /// #3057: a bare server UNC is a place to open (its share list), decided by its shape alone.
    /// `is_dir` must not even be asked — it is false for `\\HOST`, and in production it would also
    /// probe the network.
    #[test]
    fn classify_paths_sends_bare_server_unc_to_show_folders() {
        for raw in [r"\\HOST", r"\\HOST\", "//HOST"] {
            let paths = vec![PathBuf::from(raw)];
            assert_eq!(
                classify_paths(paths.clone(), |p| panic!("is_dir asked for {p:?}")),
                IpcCommand::ShowFolders(paths),
                "{raw}"
            );
        }
        // Mixed with a real directory it still stays on the folder side.
        let dir = PathBuf::from(r"C:\dir");
        let paths = vec![PathBuf::from(r"\\HOST"), dir.clone()];
        assert_eq!(
            classify_paths(paths.clone(), move |p| *p == dir),
            IpcCommand::ShowFolders(paths)
        );
    }

    /// #3057: when a bare server UNC is mixed with a file (so the whole command is `ShowItems`), it
    /// opens itself instead of `\` (the parent `Path::parent()` gives) with `HOST` selected.
    #[test]
    fn show_items_target_bare_server_opens_itself() {
        for raw in [r"\\HOST", r"\\HOST\"] {
            let (open, name) = show_items_target(Path::new(raw), no_archives);
            assert_eq!(
                open,
                VirtualPath::from_physical(PathBuf::from(raw)),
                "{raw}"
            );
            assert_eq!(name, None, "{raw}");
        }
    }

    /// #3057: argv normalization keeps a bare server UNC a server (`GetFullPathNameW` only turns the
    /// slashes around), so the classification above sees the same shape. The spelling is compared
    /// as a string: `PathBuf` equality goes by components, under which `//HOST`, `\\HOST` and
    /// `\\HOST\` are all equal.
    #[test]
    fn normalize_args_keeps_bare_server_unc() {
        use std::ffi::OsString;
        let normalized = normalize_args(vec![OsString::from(r"\\HOST"), OsString::from("//HOST")]);
        let spelled: Vec<_> = normalized.iter().map(|p| p.as_os_str()).collect();
        assert_eq!(spelled, [r"\\HOST", r"\\HOST"]);
        for path in &normalized {
            assert_eq!(unc_server_root(path).as_deref(), Some("HOST"), "{path:?}");
        }
    }
}
