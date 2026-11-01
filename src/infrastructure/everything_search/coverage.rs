//! Decides whether Everything's index covers the **whole** base (#651, a review finding of
//! PR#2096).
//!
//! The "is there at least one row under the base" check of `covers` alone misjudges the case where
//! only **part** of the base is in the index as "indexed". The index does not return that part, and
//! the later re-check **cannot recover what is not there**, so the result diverges from a scan. The
//! gaps arise from two directions:
//!
//! - **The index scope** (what goes into the index): the list of NTFS/ReFS volumes (per volume,
//!   "include", "root" and "include-only") and the folder index (`folders`). If no root contains
//!   the whole base, part of the base (e.g. `D:\share` when only `D:\share\public` is in the index)
//!   is not covered.
//! - **Exclusions** (what is dropped from within the scope): excluded folders, file patterns,
//!   hidden/system.
//!
//! IPC 1.4 has no way to ask "is this path in the index", so Everything's own settings
//! (`Everything.ini`) are read to check both. The way it falls is **conservative** — when it cannot
//! be proven, it is regarded as "not covered" and falls to a scan. A scan is slow but does not miss
//! anything (the same choice as not taking on Google Drive's server-side search;
//! `docs/dev/development/search_backends.md`).
//!
//! # Where the settings file is
//!
//! 1. If the command line has `-config <ini>`, that file (official specification; a path relative
//!    to the executable is accepted too). The command line is read from the PEB of the process that
//!    owns the IPC window. **If it cannot be read, "not covered"** — assuming the default location
//!    would silently lose rows only in an operation that passes settings with exclusions through
//!    `-config`.
//! 2. If `Everything.ini` beside the executable has `app_data=1`,
//!    `%APPDATA%\Everything\Everything.ini`; otherwise (portable operation) the file beside it
//!    itself.
//!
//! # Keys that are read (spellings measured with Everything 1.4.1)
//!
//! | Key | Meaning | Decision |
//! | --- | --- | --- |
//! | `ntfs_volume_paths` / `_roots` / `_includes` / `_include_onlys` (same for `refs_`) | The index scope per volume (parallel lists) | In scope if there is an entry with `includes=1` and an empty include-only whose `path\root\` matches the head of the base |
//! | `folders` | The list of the folder index | In scope if an entry matches the head of the base |
//! | `exclude_hidden_files_and_folders=1` / `exclude_system_files_and_folders=1` | Do not index hidden/system items | Not covered (a scan lists hidden items too) |
//! | `exclude_list_enabled=1` and `exclude_files` / `include_only_files` non-empty | File name patterns | Not covered (applies to every base) |
//! | `exclude_list_enabled=1` and an entry of `exclude_folders` overlaps the base | Folder exclusion | If it overlaps (inside the base, an ancestor, or contains a wildcard), not covered |
//!
//! There are two ways to write a list (the quoted comma form of `ntfs_volume_paths="C:","Q:"` and
//! the plain comma form of `ntfs_volume_includes=1,1`; `exclude_folders` is `;`-separated).

use std::path::{Path, PathBuf};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::{
    OpenProcess, PEB, PROCESS_BASIC_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, QueryFullProcessImageNameW,
    RTL_USER_PROCESS_PARAMETERS,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::PWSTR;

/// The settings of `Everything.ini` that matter for the coverage decision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSettings {
    /// The roots that go into the index (`X:\` / `X:\root\` / an entry of the folder index; all
    /// with a trailing `\`). Volumes that are "not included" and volumes with include-only are not
    /// listed (the latter has only part of it in the index, so it is conservatively regarded as out
    /// of scope).
    pub roots: Vec<String>,
    pub list_enabled: bool,
    pub hidden: bool,
    pub system: bool,
    pub files: Vec<String>,
    pub include_only_files: Vec<String>,
    pub folders: Vec<String>,
}

impl IndexSettings {
    /// Reads from the text of `Everything.ini`. A missing key takes Everything's default.
    pub fn parse(ini: &str) -> Self {
        let mut s = Self::default();
        let mut volumes: Vec<VolumeLists> = vec![VolumeLists::default(), VolumeLists::default()];
        for line in ini.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim_end_matches('\r');
            let key = key.trim();
            // `ntfs_volume_*` / `refs_volume_*` are parallel lists of the same shape for each file
            // system.
            let volume = match key.split_once('_') {
                Some(("ntfs", rest)) => Some((0usize, rest)),
                Some(("refs", rest)) => Some((1usize, rest)),
                _ => None,
            };
            if let Some((kind, suffix)) = volume {
                match suffix {
                    "volume_paths" => volumes[kind].paths = split_list(value),
                    "volume_roots" => volumes[kind].roots = split_list(value),
                    "volume_includes" => volumes[kind].includes = split_list(value),
                    "volume_include_onlys" => volumes[kind].include_onlys = split_list(value),
                    _ => {}
                }
                continue;
            }
            match key {
                "exclude_list_enabled" => s.list_enabled = value == "1",
                "exclude_hidden_files_and_folders" => s.hidden = value == "1",
                "exclude_system_files_and_folders" => s.system = value == "1",
                "exclude_files" => s.files = non_empty(split_list(value)),
                "include_only_files" => s.include_only_files = non_empty(split_list(value)),
                "exclude_folders" => s.folders = non_empty(split_list(value)),
                "folders" => s.roots.extend(
                    non_empty(split_list(value))
                        .iter()
                        .map(|f| with_trailing_sep(f)),
                ),
                _ => {}
            }
        }
        for lists in volumes {
            s.roots.extend(lists.indexed_roots());
        }
        s
    }

    /// Whether **everything** under the base `base_prefix` (in the form `C:\base\`;
    /// [`super::syntax::base_prefix`]) can be said to be in the index. If not, returns the reason
    /// (an English sentence for the log).
    pub fn covers_fully(&self, base_prefix: &str) -> Result<(), String> {
        let base = base_prefix.to_lowercase();
        if !self
            .roots
            .iter()
            .any(|root| base.starts_with(&root.to_lowercase()))
        {
            return Err("no indexed volume or folder contains the whole base".into());
        }
        if self.hidden {
            return Err("hidden items are excluded from the index".into());
        }
        if self.system {
            return Err("system items are excluded from the index".into());
        }
        if !self.list_enabled {
            return Ok(());
        }
        if !self.files.is_empty() {
            return Err("file name patterns are excluded".into());
        }
        if !self.include_only_files.is_empty() {
            return Err("only some file name patterns are indexed".into());
        }
        for folder in &self.folders {
            if folder.contains(['*', '?']) {
                return Err(format!(
                    "an excluded folder pattern may match below the base: {folder}"
                ));
            }
            if overlaps(folder, base_prefix) {
                return Err(format!("an excluded folder overlaps the base: {folder}"));
            }
        }
        Ok(())
    }

    /// Whether the ini beside the executable has `app_data=1` (the settings are on the `%APPDATA%`
    /// side).
    pub(crate) fn app_data_flag(beside_ini: &str) -> bool {
        beside_ini
            .lines()
            .any(|l| l.trim_end_matches('\r').trim() == "app_data=1")
    }
}

/// The parallel lists per volume (`ntfs_volume_*` / `refs_volume_*`).
#[derive(Debug, Default)]
struct VolumeLists {
    paths: Vec<String>,
    roots: Vec<String>,
    includes: Vec<String>,
    include_onlys: Vec<String>,
}

impl VolumeLists {
    /// The roots of the volumes included in the index (`C:\` / `Q:\home\x\`). A volume whose
    /// `includes` is not `1`, or that has include-only, is dropped as out of scope.
    fn indexed_roots(&self) -> Vec<String> {
        self.paths
            .iter()
            .enumerate()
            .filter(|(i, _)| self.includes.get(*i).is_some_and(|v| v == "1"))
            .filter(|(i, _)| self.include_onlys.get(*i).is_none_or(|v| v.is_empty()))
            .map(|(i, path)| {
                let root = self.roots.get(i).map(String::as_str).unwrap_or("");
                let mut full = with_trailing_sep(path);
                if !root.is_empty() {
                    full.push_str(&with_trailing_sep(root));
                }
                full
            })
            .collect()
    }
}

/// Drops empty entries from a list whose positions mean nothing (because the quoted comma form
/// keeps an empty entry as a position).
fn non_empty(items: Vec<String>) -> Vec<String> {
    items.into_iter().filter(|s| !s.is_empty()).collect()
}

fn with_trailing_sep(path: &str) -> String {
    let mut p = path.replace('/', "\\");
    if !p.ends_with('\\') {
        p.push('\\');
    }
    p
}

/// Turns the quoted comma form `"a","b"`, the plain comma form `1,1` and the `;` separation `a;b`
/// into a sequence of entries. An empty entry is kept **with its position** (so that the indexes of
/// parallel lists do not shift). The `;` separation drops empty entries (the list of excluded
/// folders has no positional meaning).
fn split_list(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    if value.starts_with('"') {
        split_quoted_list(value)
    } else if value.contains(',') && !value.contains(';') {
        value.split(',').map(|s| s.trim().to_string()).collect()
    } else {
        // `;` separation. A folder whose name contains `;` cannot be expressed, but that is the
        // same as how Everything itself reads it (splitting the same way matches the range
        // Everything excludes).
        value
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// The quoted comma form (`"a","b"`). **A `,` inside quotes is not a separator** (a Windows folder
/// name can contain `,`, so splitting `"C:\foo,bar"` into `C:\foo` and `bar` would miss an overlap
/// with an exclusion; a review finding of PR#2096). Inside quotes `\` escapes the next character
/// (`"\\?\Volume{…}"` was measured; `\"` is read by the same rule). A fragment that is not quoted
/// becomes one entry as it is.
fn split_quoted_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut chars = value.chars().peekable();
    loop {
        // Skip separators and whitespace.
        while matches!(chars.peek(), Some(c) if *c == ',' || c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else {
            break;
        };
        let mut item = String::new();
        if first == '"' {
            chars.next();
            loop {
                match chars.next() {
                    None | Some('"') => break,
                    Some('\\') => {
                        if let Some(escaped) = chars.next() {
                            item.push(escaped);
                        }
                    }
                    Some(c) => item.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                item.push(c);
                chars.next();
            }
            item = item.trim().to_string();
        }
        items.push(item);
    }
    items
}

/// Whether the excluded folder `folder` overlaps the base `base_prefix` (inside the base, the base
/// itself, or an ancestor of the base). The comparison aligns the trailing `\` and ignores case.
fn overlaps(folder: &str, base_prefix: &str) -> bool {
    let folder = with_trailing_sep(folder).to_lowercase();
    let base = base_prefix.to_lowercase();
    folder.starts_with(&base) || base.starts_with(&folder)
}

/// Reads the settings file of the process that owns the IPC window `everything` and decides whether
/// the whole base is in the index.
///
/// It is also `Err` when the location of the settings file cannot be determined or the file cannot
/// be read (see the module description).
pub fn base_fully_indexed(everything: HWND, base_prefix: &str) -> Result<(), String> {
    let mut pid = 0u32;
    // SAFETY: `everything` is the window found just before. `pid` is a valid write destination.
    unsafe { GetWindowThreadProcessId(everything, Some(&mut pid)) };
    if pid == 0 {
        return Err("could not identify the Everything process".into());
    }
    let exe = process_image_path(pid).ok_or("could not locate Everything.exe")?;
    let command_line =
        process_command_line(pid).ok_or("could not read the Everything command line")?;
    let ini = settings_file_for(&exe, &command_line).ok_or("could not locate Everything.ini")?;
    let text = std::fs::read(&ini)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("could not read {}: {e}", ini.display()))?;
    IndexSettings::parse(&text)
        .covers_fully(base_prefix)
        .map_err(|why| format!("{why} ({})", ini.display()))
}

/// Decides where the settings really are.
///
/// `-config <ini>` on the command line has the highest priority (if relative, based on the
/// executable's folder). If there is none, it looks at `Everything.ini` beside the executable, and
/// with `app_data=1` it is `%APPDATA%\Everything\Everything.ini`; otherwise (`app_data=0` or no key
/// = portable) the file beside it itself. If the file beside it does not exist, only the
/// `%APPDATA%` side is tried.
pub(crate) fn settings_file_for(exe: &Path, command_line: &str) -> Option<PathBuf> {
    let exe_dir = exe.parent()?;
    if let Some(custom) = config_override(command_line) {
        let custom = if custom.is_absolute() {
            custom
        } else {
            exe_dir.join(custom)
        };
        return Some(custom);
    }
    let beside = exe_dir.join("Everything.ini");
    let appdata = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Everything").join("Everything.ini"));
    match std::fs::read_to_string(&beside) {
        Ok(text) if IndexSettings::app_data_flag(&text) => appdata.filter(|p| p.is_file()),
        Ok(_) => Some(beside),
        Err(_) => appdata.filter(|p| p.is_file()),
    }
}

/// `-config <ini>` / `/config <ini>` on the command line (case-insensitive; the value may be
/// quoted).
pub(crate) fn config_override(command_line: &str) -> Option<PathBuf> {
    let args = split_command_line(command_line);
    // A switch can start with `-` or `/` (the official command line specification).
    let is_config = |a: &String| {
        a.strip_prefix(['-', '/'])
            .is_some_and(|name| name.eq_ignore_ascii_case("config"))
    };
    let at = args.iter().position(is_config)?;
    args.get(at + 1)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Windows command-line splitting (an argument that contains whitespace is enclosed in `"…"`).
/// Escapes (`\"`) do not appear in paths, so they are not handled.
fn split_command_line(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_token = false;
    for c in command_line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has_token = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// The path of the process's executable.
fn process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: failure is a `Result`. A handle that succeeded is closed inside this function.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is valid. `buf` is a write destination of `len` characters, and `len` is
    // updated to the actual length.
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    close(handle);
    result.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

/// The command line of the process. Reads PEB → `RTL_USER_PROCESS_PARAMETERS.CommandLine`.
///
/// It assumes the same bit width (x64 on both sides). When it cannot be read (permissions, a
/// protected process, a different bit width) it is `None`, and the caller falls to "not covered".
pub(crate) fn process_command_line(pid: u32) -> Option<String> {
    // SAFETY: failure is a `Result`. A handle that succeeded is closed inside this function.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
    }
    .ok()?;
    let result = read_command_line(handle);
    close(handle);
    result
}

fn read_command_line(handle: HANDLE) -> Option<String> {
    let mut info = PROCESS_BASIC_INFORMATION::default();
    let mut returned = 0u32;
    // SAFETY: `info` is a valid write destination for one `PROCESS_BASIC_INFORMATION`.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut returned,
        )
    };
    if status.is_err() || info.PebBaseAddress.is_null() {
        return None;
    }
    let mut peb = PEB::default();
    // SAFETY: `peb` is a valid write destination for one `PEB`. The source is the other process's
    // PEB.
    unsafe {
        ReadProcessMemory(
            handle,
            info.PebBaseAddress as *const _,
            &mut peb as *mut _ as *mut _,
            std::mem::size_of::<PEB>(),
            None,
        )
    }
    .ok()?;
    if peb.ProcessParameters.is_null() {
        return None;
    }
    let mut params = RTL_USER_PROCESS_PARAMETERS::default();
    // SAFETY: `params` is a valid write destination for the structure.
    unsafe {
        ReadProcessMemory(
            handle,
            peb.ProcessParameters as *const _,
            &mut params as *mut _ as *mut _,
            std::mem::size_of::<RTL_USER_PROCESS_PARAMETERS>(),
            None,
        )
    }
    .ok()?;
    let len = params.CommandLine.Length as usize / 2;
    if params.CommandLine.Buffer.is_null() {
        return None;
    }
    let mut units = vec![0u16; len];
    // SAFETY: `units` is a valid write destination for `len` characters. The source is the other
    // process's string buffer.
    unsafe {
        ReadProcessMemory(
            handle,
            params.CommandLine.Buffer.0 as *const _,
            units.as_mut_ptr() as *mut _,
            len * 2,
            None,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&units))
}

fn close(handle: HANDLE) {
    // SAFETY: a valid handle that we opened ourselves.
    unsafe {
        let _ = CloseHandle(handle);
    }
}
