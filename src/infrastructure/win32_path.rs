//! UTF-16 conversion when passing paths to Win32 (#1198 / #1327).
//!
//! # This is the only way to build them
//!
//! When a local path is passed to a Win32 file API, use only the entry points of this module.
//! Passing `to_wide(path.as_os_str())` directly makes that call fail silently on a path longer
//! than `MAX_PATH` (260). The entry points are gathered here because **with two conversions,
//! fixing only one of them leaves the checks green**.
//!
//! | Entry point | What it points at | Where to use it |
//! | --- | --- | --- |
//! | [`file_api_wide`] | Keeps the resolution of the ordinary namespace | The default. Routes that resolve a string the user typed as it is |
//! | [`existing_item_wide`] / [`existing_dir_enum_pattern`] / [`existing_item_path`] | **That item** the app holds | Listing, querying, watching, size (#1719), attributes / timestamps / signature verification (#1727). Falls to `exact_wide` automatically for an abnormal name |
//! | [`exact_wide`] / [`exact_path`] | The name itself (always made verbatim) | Operations on an item with an abnormal name (#1706) |
//!
//! There is exactly one entry point that does a **query** instead of a conversion —
//! [`short_path`] (the 8.3 short name, #1413). It touches the real entity, so unlike the three
//! entry points above, calling it has a cost.
//!
//! # The API families behave in opposite ways (measured in #1327)
//!
//! Result of measuring an existing 300-character directory with two probes that differ in whether
//! the `longPathAware` manifest is present:
//!
//! | API | no manifest, ordinary form | no manifest, `\\?\` | manifest present, ordinary form |
//! | --- | --- | --- | --- |
//! | `GetFileAttributesW` | ERR(3) | **OK** | OK |
//! | `FindFirstFileW` | ERR(3) | **OK** | OK |
//! | `CreateFileW` | ERR(3) | **OK** | OK |
//! | `GetLongPathNameW` | ERR(3) | OK (returned with the `\\?\` prefix) | OK |
//! | `SHCreateItemFromParsingName` | OK | **ERR(0x80070057)** | OK |
//!
//! In short:
//!
//! - **File APIs (kernel32)**: with `\\?\` attached they work without the manifest or the registry
//!   value. This is the job of [`file_api_wide`].
//! - **Shell APIs** (`SHCreateItemFromParsingName` / `SHParseDisplayName` / `ShellExecuteW`):
//!   `\\?\` gives **`E_INVALIDARG` regardless of length**. It breaks even short paths, so
//!   **never pass it**. The ordinary form resolves even a long path. This boundary is pinned,
//!   with the measurement, by `shell_api_rejects_verbatim_paths`.
//!
//! # On a machine where the manifest has no effect, only "create" breaks (measured in #1705)
//!
//! When the **logical AND** of the `longPathAware` declaration and the registry value above is
//! false (the registry default is 0), the "no manifest, ordinary form" column of the table above
//! happens as it is. On the shell side, however, the only thing that actually breaks is
//! `IFileOperation::NewItem` (creating a new folder) — rename, delete, copy / move, properties,
//! icons, thumbnails and sync state all worked beyond 260.
//!
//! **Do not explain it by falling back to 8.3 short names.** It worked even on a tree where short
//! names stacked deeply make the 8.3 short form 314 characters (i.e. it exceeds 260 even after
//! the fallback), and `SIGDN_FILESYSPATH` came back in the long form. This is a measurement, not
//! a contract, so do not write "long paths are supported". For the details, and the reason it was
//! decided not to fall to the non-shell route, see `docs/dev/specs/filesystem/path_handling.md`
//! §4.8.
//!
//! # Do not leak verbatim outward
//!
//! The converted form stays closed inside the Win32 call site. An API that **returns a path**,
//! such as `GetLongPathNameW`, returns it with the `\\?\` prefix still on, so it is restored with
//! [`strip_verbatim_prefix`]. If it leaked, the shape of the paths the app holds would change
//! per route, and matching paths against each other (`transfer::match_key` and the shell capture
//! side's `SIGDN_FILESYSPATH`) would stop agreeing.
//!
//! # Some names cannot be addressed by the shell (#1706)
//!
//! [`file_api_wide`] decides "do not convert a path that depends on the resolution of the
//! ordinary namespace" — this is **the default for handling ordinary paths**, and it does not fit
//! a call that wants to point at an abnormal name itself. The entry points that point at the name
//! itself are [`exact_wide`] / [`exact_path`], and they may be used only for operations on an
//! item for which [`is_shell_addressable`] is false. The default is not changed (to prevent a
//! regression of #1198).
//!
//! # A call that wants to point at "that item" is not served by the default (#1719)
//!
//! For a call that **already holds an existing item**, such as listing, querying or watching, the
//! default conversion not only fails but **points at the neighboring item** (enumerating
//! `C:\dir\dotdir.\*` returns the contents of the neighboring `dotdir`; measured). These go
//! through [`existing_item_wide`] — the choice between the two is placed in one spot, and the
//! caller only has to say "I want to point at that item".

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The UTF-16 code unit of the path separator `\`.
const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
/// `\\?\`
const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];
/// `UNC\`
const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, BACKSLASH];

/// Whether making the path verbatim would **change its meaning** (#1198, a PR#1204 review
/// finding).
///
/// With `\\?\` attached, the OS stops normalizing the path altogether. If a path that depends on
/// the resolution the ordinary namespace silently performs is made verbatim as it is, **it queries
/// something else and makes a healthy folder look gone**. The differences confirmed on a real
/// machine are as follows (`GetFileAttributesW` when only `foo\bar` exists):
///
/// | Path | Ordinary | verbatim | `Path::exists()` |
/// | --- | --- | --- | --- |
/// | `foo.\bar` (trailing period in a middle segment) | OK | err=3 | true |
/// | `foo \bar` (trailing space in a middle segment) | err=3 | err=3 | false |
/// | `foo\bar.` (trailing period) | OK | err=2 | true |
/// | `foo\bar ` (trailing space) | OK | err=2 | true |
/// | `foo\.\bar` | OK | err=3 | true |
///
/// To keep the result of the ordinary namespace, a path is not converted when **a segment is `.`
/// or `..` itself** or **it ends with a period or a space**. A short path can still be queried as
/// usual without conversion (all that is lost is long path support beyond `MAX_PATH`, and a name
/// of this kind arriving together with a long path practically never happens).
///
/// This decision "do not convert" **collides head-on with rescuing abnormal names (trailing
/// period / space)**. Rescuing them requires a decision to drop the resolution of the ordinary
/// namespace, so it is handled in a separate Issue.
///
/// [`std::path::Path::components`] **cannot be used** for the check. A `.` in the middle is
/// normalized and not enumerated (`C:\foo\.\bar` becomes the two components `foo` and `bar`), so
/// it would slip through the guard. Because it looks at raw UTF-16 code units, it does not break
/// surrogates either (the separators, `.` and the space are all ASCII, so there is no room to
/// mistake them for the trail unit of a surrogate).
fn relies_on_win32_normalization(units: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    units.split(|&u| u == BACKSLASH || u == SLASH).any(|seg| {
        seg == [DOT] || seg == [DOT, DOT] || matches!(seg.last(), Some(&DOT) | Some(&SPACE))
    })
}

/// Whether `seg` is a **bare** reserved device name, one with no extension (#1706, #3252).
///
/// Once an extension is attached, as in `CON.txt`, the name is treated as an ordinary file —
/// kernel32, the shell and `IFileOperation` all accept it (measured). Only the bare form counts
/// here, so a segment containing `.` is never one, and the segment is matched **whole**
/// ([`crate::domain::file_name::is_reserved_device_stem`], no trimming): `CON\u{3000}` keeps its
/// ideographic space on disk and is an ordinary item (#3252 review P2), while a trailing ASCII
/// space is already decided above. The set itself is the single rule in
/// [`crate::domain::file_name::is_reserved_device_name`]; this list used to be a copy that lacked
/// `CONIN$`, `CONOUT$` and the superscript `COM` / `LPT` digits, although the shell refuses those
/// bare names exactly like `CON` (`SHParseDisplayName` → `0x800704B0`, measured on Windows 11 26H2
/// build 26300 for `CONIN$`, `CONOUT$`, `COM¹`-`COM³`, `LPT¹`, `LPT³`; `CONIN$.txt` and `COM¹.txt`
/// parse). The input validation at creation time looks as far as the stem and rejects broadly;
/// that one exists to stop "the user mistyped", which is why the extension test stays here.
///
/// A segment that is not valid UTF-16 (a lone surrogate, #1563) cannot be a reserved name — they
/// are all BMP characters — so it is decided without a lossy conversion.
fn is_bare_reserved_device_name(seg: &[u16]) -> bool {
    !seg.contains(&(b'.' as u16))
        && String::from_utf16(seg)
            .is_ok_and(|name| crate::domain::file_name::is_reserved_device_stem(&name))
}

/// Whether this name can be addressed by the shell API (#1706).
///
/// For a name that cannot be addressed, `SHCreateItemFromParsingName` / `ILCreateFromPathW` /
/// `SHCreateItemFromRelativeName` all fail, and the `IShellItem` to hand to `IFileOperation`
/// cannot be built. Measured on Windows 11 26200 / local NTFS (2026-08-16):
///
/// | Name | Listing | kernel32 ordinary form | kernel32 `\\?\` | Shell parsing name |
/// | --- | --- | --- | --- | --- |
/// | `foo.` / `foo ` | Returned in the real spelling | `ERROR_FILE_NOT_FOUND` | OK | `0x80070002` |
/// | `CON` / `AUX` / `COM1` (bare) | Returned in the real spelling | OK (points at the real entity) | OK | `0x800704B0` |
/// | `CON.txt` / `PRN.txt` | Returned in the real spelling | OK | OK | **OK** |
///
/// The nasty part is that **with a trailing period / space the ordinary form can point at
/// something else**: the ordinary form of `CON.` drops the trailing period and resolves to the
/// existing `CON`. That is why, for an item for which this predicate is true, [`exact_wide`] /
/// [`exact_path`] are used (operating through the ordinary form would delete or rename **another
/// item the user did not choose**).
///
/// The check is done on raw UTF-16 code units. Going through `to_string_lossy()` would replace a
/// name containing a lone surrogate with U+FFFD and turn it into a different name (#1563). The
/// separators, `.`, the space and the reserved names are all ASCII, so there is no room to
/// mistake them for the trail unit of a surrogate.
pub fn is_shell_addressable(name: &OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = name.encode_wide().collect();
    !is_shell_unaddressable_units(&units)
}

/// Whether any segment of the path is a name the shell cannot address (#1706).
///
/// If an ancestor has an abnormal name, the items under it cannot be addressed by the shell either
/// (the parsing name of `C:\dot.\child.txt` fails in resolving the ancestor). That is why every
/// segment is examined, not just the leaf.
pub fn has_shell_unaddressable_component(path: &Path) -> bool {
    first_shell_unaddressable_component(path).is_some()
}

/// Whether the shell's Recycle Bin refuses the item at `path` because of its length (#3048).
///
/// True when the full path is `MAX_PATH` (260) UTF-16 code units or longer. Measured on Windows 11
/// 26300 / local NTFS with `LongPathsEnabled=1` (2026-11-15): a file of 259 units goes to the Recycle
/// Bin; at 260 and above `IFileOperation::DeleteItem` with `FOF_ALLOWUNDO` deletes it
/// **permanently**, with no error and no question, even when `FOF_WANTNUKEWARNING` is set. The
/// registry value and the manifest declaration do not change this.
///
/// Only the item's own path is examined. A short folder whose **descendants** are that long is
/// also refused by the Recycle Bin, but the shell does ask about that case once
/// `FOF_WANTNUKEWARNING` is set (`crud::delete_flags`), so it needs no walk here.
///
/// Counted in code units, not characters: a character outside the BMP takes two, exactly as in
/// the buffer the shell checks.
pub fn exceeds_recycle_bin_path_limit(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    const MAX_PATH: usize = 260;
    path.as_os_str().encode_wide().count() >= MAX_PATH
}

/// Returns the **first** segment in the path that is a name the shell cannot address (#1720).
///
/// The substance of [`has_shell_unaddressable_component`]. It is needed to put "which name should
/// be fixed" in the error text, and scanning separately from the predicate would let the check
/// and the display drift apart (only the display would follow a different rule).
pub fn first_shell_unaddressable_component(path: &Path) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    units
        .split(|&u| u == BACKSLASH || u == SLASH)
        .find(|seg| is_shell_unaddressable_units(seg))
        .map(OsString::from_wide)
}

fn is_shell_unaddressable_units(seg: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    if seg.is_empty() {
        return false;
    }
    // `.` / `..` are path syntax, not names. Returning true here would turn a path containing a
    // relative component wholesale into an "abnormal name" and drop it to the exact route.
    if seg == [DOT] || seg == [DOT, DOT] {
        return false;
    }
    if matches!(seg.last(), Some(&DOT) | Some(&SPACE)) {
        return true;
    }
    is_bare_reserved_device_name(seg)
}

/// Converts a path to the UTF-16 (NUL-terminated) to hand to a Win32 **file API**. When possible
/// it makes the **extended-length form** (`\\?\C:\…` / `\\?\UNC\server\share\…`).
///
/// Do not pass the result to a shell API (see the module header; `\\?\` gives `E_INVALIDARG` even
/// for a short path).
///
/// # When it does not convert
///
/// A verbatim path is not normalized by the OS (`.` / `..` are not resolved and `/` is not treated
/// as a separator). What would change meaning if converted is passed as it is:
///
/// - A relative path (an archive-internal path, etc.) — there is no origin, so it cannot be made
///   verbatim
/// - One that already starts with `\\?\` / `\\.\` — the prefix is not attached twice
/// - One that depends on the normalization of the ordinary namespace
///   ([`relies_on_win32_normalization`])
///
/// # Assembly stays in UTF-16 code units
///
/// Going through `to_string_lossy()` midway would replace a folder name containing a **lone
/// surrogate**, which is valid on Windows, with U+FFFD, and hand Win32 **another path that does
/// not exist** (#1563). Attaching the prefix and replacing `/` with `\` both touch only ASCII code
/// units, so surrogates are left untouched.
pub fn file_api_wide(path: &Path) -> Vec<u16> {
    convert(path, Resolution::ViaNormalNamespace)
}

/// Converts a path to the UTF-16 (NUL-terminated) to hand to a Win32 file API as "**the name
/// itself**".
///
/// The difference from [`file_api_wide`] is that it **always** makes verbatim even a path that
/// depends on the normalization of the ordinary namespace (trailing period / space).
/// `C:\dir\foo.` points at the item literally named `foo.`, not at the normalized `C:\dir\foo`.
///
/// It may be used only for operations on an item for which [`is_shell_addressable`] is false
/// (#1706). Used on an ordinary path it would miss "paths the ordinary namespace can resolve"
/// such as `C:\foo.\bar`, and reproduce the #1198 regression "the displayed folder vanished".
///
/// `.` / `..` are not resolved in verbatim form, so **normalize before calling**
/// (`domain::virtual_path::normalize_path_buf`). This function does not normalize.
pub fn exact_wide(path: &Path) -> Vec<u16> {
    convert(path, Resolution::ExactName)
}

/// Converts to the form that points at "**that item**" the app holds (#1719).
///
/// **The choice between** [`file_api_wide`] (the default) **and** [`exact_wide`] (the name itself)
/// **is placed in this one spot.** A call that "already holds an existing item and wants to query,
/// watch or enumerate it", such as a listing, the tree or the restore path of the settings, goes
/// through this. An abnormal name gets `exact_wide`, anything else gets `file_api_wide`.
///
/// # Why the default is not enough (measured. Windows 11 26200 / local NTFS, 2026-08-16)
///
/// The ordinary namespace **drops the trailing period of a segment, even in a middle segment**.
/// That is, enumerating `C:\dir\dotdir.\*` becomes `C:\dir\dotdir\*` — if an ordinary `dotdir`
/// sits next to it, **no error occurs and the neighbor's contents are returned**. Both
/// `FindFirstFileW` and `GetFileAttributesW` succeed, so to the app it looks as if it were opened
/// correctly.
///
/// | What exists | Listing `dotdir.` with the default conversion | Listing through this entry point |
/// | --- | --- | --- |
/// | only `dotdir.` | `ERROR_PATH_NOT_FOUND` | its own children |
/// | `dotdir.` and `dotdir` | **the children of `dotdir`** (silently) | its own children |
///
/// **A trailing space is not dropped in a middle segment** (`C:\dir\spacedir \child.txt` reaches
/// the real entity even in the ordinary form), so the symptom appears only for a trailing period
/// and for the last segment of the path (query, watch, size). Still, the check is not split in
/// two — when [`has_shell_unaddressable_component`] is true it falls to `exact_wide`. The exact
/// form always points at the correct real entity for either name (measured).
///
/// # The default ([`file_api_wide`]) is left as it is
///
/// The #1198 protection, that `C:\foo.\bar` typed by the user resolves to `C:\foo\bar` in the
/// ordinary namespace, stays on the default side. This entry point is used only by calls that
/// "hold the item of that name", and not by routes that resolve a string the user typed as it is
/// (a path containing `.` / `..`) (`.` / `..` make [`has_shell_unaddressable_component`] return
/// false, so they are not converted here either).
///
/// However, **when an abnormal name and `.` / `..` are mixed in the same path, it falls to the
/// exact side, where `.` / `..` are not resolved** (`C:\dotdir.\..\other`). As with
/// [`exact_wide`], pass the path through `domain::virtual_path::normalize_path_buf` before the
/// call (`list_directory` does so). This function does not normalize.
pub fn existing_item_wide(path: &Path) -> Vec<u16> {
    if has_shell_unaddressable_component(path) {
        exact_wide(path)
    } else {
        file_api_wide(path)
    }
}

/// Returns the same conversion as [`exact_wide`] as a `PathBuf` (to hand to `std::fs`).
///
/// `std::fs` attaches `\\?\` by itself, but that conversion assumes the normalization of the
/// ordinary namespace, so it does not reach a name with a trailing period / space. If you
/// **convert to the verbatim form first and then pass it**, std uses an already-verbatim path as
/// it is. Even for an API that builds paths itself as it descends, such as recursive deletion
/// (`remove_dir_all`), the prefix is carried on to the children.
pub fn exact_path(path: &Path) -> PathBuf {
    path_from_wide(exact_wide(path))
}

/// Returns the form that points at "**that item**" the app holds, as a `PathBuf` (to hand to
/// `std::fs`; #1727).
///
/// The `std::fs` version of [`existing_item_wide`]; the choice between the two is in the same one
/// spot (this function does not decide [`has_shell_unaddressable_component`] by itself).
/// `std::fs` attaches `\\?\` by itself, but that conversion assumes the normalization of the
/// ordinary namespace, so it does not reach a name with a trailing period / space and **returns
/// the information of a neighboring item** (`symlink_metadata(r"C:\dir\dot.")` reads `dot`).
///
/// As with [`exact_path`], `.` / `..` are not resolved, so pass the path through
/// `domain::virtual_path::normalize_path_buf` before the call.
pub fn existing_item_path(path: &Path) -> PathBuf {
    path_from_wide(existing_item_wide(path))
}

/// Turns NUL-terminated UTF-16 back into a `PathBuf` (the form to hand to `std::fs`).
///
/// The step of removing the terminator is not written twice, in [`exact_path`] and
/// [`existing_item_path`] — forgetting to remove it on only one side would hand `std::fs` a
/// **path that does not exist**, with a NUL at the end of the name.
fn path_from_wide(mut units: Vec<u16>) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    units.pop(); // Remove the NUL terminator
    PathBuf::from(OsString::from_wide(&units))
}

/// Which way to lean the resolution of the path.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resolution {
    /// Keep the resolution of the ordinary namespace (the default. `C:\foo.\bar` keeps pointing at
    /// `C:\foo\bar`).
    ViaNormalNamespace,
    /// Point at the name itself (rescuing an abnormal name; #1706).
    ExactName,
}

fn convert(path: &Path, resolution: Resolution) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    fn terminated(mut units: Vec<u16>) -> Vec<u16> {
        units.push(0);
        units
    }

    let units: Vec<u16> = path.as_os_str().encode_wide().collect();

    if !path.is_absolute() {
        return terminated(units);
    }
    // A path that depends on the normalization of the ordinary namespace points at something else
    // once made verbatim.
    if resolution == Resolution::ViaNormalNamespace && relies_on_win32_normalization(&units) {
        return terminated(units);
    }

    // A verbatim path does not treat `/` as a separator, so align it to `\`. Done only when
    // converting (the `/` of an already-verbatim path may be part of a name, and touching it
    // would make it something else).
    let normalized = || -> Vec<u16> {
        units
            .iter()
            .map(|&u| if u == SLASH { BACKSLASH } else { u })
            .collect()
    };

    match path.components().next() {
        // `C:\foo` → `\\?\C:\foo`
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => {
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&normalized());
            terminated(out)
        }
        // `\\server\share\foo` → `\\?\UNC\server\share\foo` (drop the leading `\\` and insert
        // `UNC\`)
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(_, _)) => {
            let body = normalized();
            let mut out = VERBATIM.to_vec();
            out.extend_from_slice(&UNC);
            // `Prefix::UNC` guarantees that the path starts with two separators.
            out.extend_from_slice(&body[2..]);
            terminated(out)
        }
        // Already verbatim (`VerbatimDisk` / `VerbatimUNC` / `Verbatim`), device names and the like
        // are left as they are.
        _ => terminated(units),
    }
}

/// Builds the enumeration pattern `<dir>\*` (NUL-terminated) for an **existing directory**.
///
/// It goes through [`existing_item_wide`], so `FindFirstFileW` reaches the real entity even for a
/// long path (#1327) and an abnormal name (#1719). If the pattern were rebuilt separately from
/// `encode_wide()`, the conversion would be missing just there, and **only the listing of a long
/// folder would come back empty** / **a folder with an abnormal name would show its neighbor's
/// contents**.
pub fn existing_dir_enum_pattern(dir: &Path) -> Vec<u16> {
    let mut units = existing_item_wide(dir);
    // Remove the trailing NUL, then add the separator and the wildcard.
    units.pop();
    if units.last() != Some(&BACKSLASH) {
        units.push(BACKSLASH);
    }
    units.push(u16::from(b'*'));
    units.push(0);
    units
}

/// Looks up the 8.3 short name (`C:\PROGRA~1\a.txt`) (#1413). Returns `None` if it cannot be
/// obtained.
///
/// **The only entry point in this module that "touches the real entity".** `GetShortPathNameW`
/// [fails if the path does not
/// exist](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getshortpathnamew)
/// (measured 2026-08-28: `ERROR_PATH_NOT_FOUND` for `C:\no\such\path`), so a route that asks
/// beforehand whether it is possible involves file I/O. On an unreachable share it can block for
/// tens of seconds (#881), so **do not use it for the enabling condition of a menu**; call it only
/// when the user runs it explicitly.
///
/// On a volume where 8.3 generation is disabled it **does not fail and returns the parts that
/// need no shortening as they are** (measured: `C:\Windows\System32\drivers\etc\hosts` is
/// identical to the input). That is, a return value equal to the input is not an error.
///
/// The conversion goes through [`existing_item_wide`] ("that item" the app holds), so it reaches
/// long paths and abnormal names, but as a result the value comes back with `\\?\` attached
/// (measured: `\\?\C:\Program Files` → `\\?\C:\PROGRA~1`). **To return to the form the app holds,
/// always pass it through [`strip_verbatim_prefix`]** — omit it here and, although the user asked
/// for 8.3, a different format with `\\?\` attached gets pasted.
pub fn short_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::PCWSTR;

    let wide = existing_item_wide(path);
    let src = PCWSTR(wide.as_ptr());
    // The first call asks for the required length (NUL included). 0 is a failure.
    let needed = unsafe { GetShortPathNameW(src, None) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { GetShortPathNameW(src, Some(&mut buf)) };
    // The return value of the second call is the length without the NUL. 0 and "did not fit in the
    // buffer" are treated as failures.
    if written == 0 || written as usize >= buf.len() {
        return None;
    }
    let stripped = strip_verbatim_prefix(&buf[..written as usize]);
    Some(PathBuf::from(OsString::from_wide(&stripped)))
}

/// Strips `\\?\` from a path Win32 returned, to return to the form the app holds.
///
/// Passing a verbatim path to `GetLongPathNameW` returns it **still verbatim** (measured: a
/// 300-character directory returns 304 characters). Used as it is, the shape of the paths the app
/// holds would change per route.
///
/// `\\?\UNC\server\share` goes back to `\\server\share` (drop `UNC\` and restore the two
/// separators). Anything not verbatim is returned as it is.
pub fn strip_verbatim_prefix(units: &[u16]) -> Vec<u16> {
    if !units.starts_with(&VERBATIM) {
        return units.to_vec();
    }
    let rest = &units[VERBATIM.len()..];
    if rest.starts_with(&UNC) {
        // Drop only the `UNC` of `UNC\server\…`. The rest is `\server\…`, so adding one `\` makes
        // it `\\server\…`.
        let mut out = vec![BACKSLASH];
        out.extend_from_slice(&rest[UNC.len() - 1..]);
        return out;
    }
    rest.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Removes the NUL terminator and views it as a string.
    fn text(p: &str) -> String {
        let w = file_api_wide(Path::new(p));
        assert_eq!(w.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    /// The Recycle Bin limit starts at exactly `MAX_PATH` code units (#3048). 259 is the last
    /// length measured to reach the Recycle Bin, 260 the first one measured to be deleted
    /// permanently; an off-by-one either way lets a file be destroyed silently or refuses one the
    /// Recycle Bin would take.
    #[test]
    fn recycle_bin_path_limit_starts_at_max_path() {
        let of_len = |n: usize| {
            let prefix = r"C:\";
            PathBuf::from(format!("{prefix}{}", "a".repeat(n - prefix.len())))
        };
        assert!(!exceeds_recycle_bin_path_limit(&of_len(259)));
        assert!(exceeds_recycle_bin_path_limit(&of_len(260)));
        assert!(exceeds_recycle_bin_path_limit(&of_len(300)));

        // A character outside the BMP counts as two code units: 257 + 2 = 259 / 258 + 2 = 260.
        let with_astral = |n: usize| PathBuf::from(format!(r"C:\{}😀", "a".repeat(n - 3)));
        assert!(!exceeds_recycle_bin_path_limit(&with_astral(257)));
        assert!(exceeds_recycle_bin_path_limit(&with_astral(258)));
    }

    #[test]
    fn file_api_wide_converts_only_what_it_may() {
        // Drive / UNC go to the extended-length form.
        assert_eq!(text(r"C:\foo\bar"), r"\\?\C:\foo\bar");
        assert_eq!(text(r"\\server\share\foo"), r"\\?\UNC\server\share\foo");
        // Separators are aligned to `\` (a verbatim path does not treat `/` as a separator).
        assert_eq!(text("C:/foo/bar"), r"\\?\C:\foo\bar");
        // The prefix is not attached twice.
        assert_eq!(text(r"\\?\C:\foo"), r"\\?\C:\foo");
        // `.` / `..` are not resolved in verbatim form, so they are left alone. **Including a `.`
        // in the middle** (`components()` normalizes and drops it, so judging by that would let it
        // slip through).
        assert_eq!(text(r"C:\foo\..\bar"), r"C:\foo\..\bar");
        assert_eq!(text(r"C:\foo\.\bar"), r"C:\foo\.\bar");
        assert_eq!(text(r"C:/foo/./bar"), r"C:/foo/./bar");
        assert_eq!(text(r"\\server\share\.\foo"), r"\\server\share\.\foo");
        assert_eq!(text(r"C:\foo\bar\.."), r"C:\foo\bar\..");
        // **A trailing period / space of a segment is also dropped by the ordinary namespace**, so
        // it is not converted. Made verbatim, it would look for `foo.` literally and miss the
        // existing `foo`.
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(text("C:\\foo \\bar"), "C:\\foo \\bar");
        // A period / space **in the middle** of a name is not normalized, so it may be converted.
        assert_eq!(text(r"C:\a.b\..c\d..e"), r"\\?\C:\a.b\..c\d..e");
        assert_eq!(text("C:\\a b\\c d"), "\\\\?\\C:\\a b\\c d");
        // A relative path (an archive-internal path, etc.) has no origin, so it cannot be
        // converted.
        assert_eq!(text(r"docs\readme.txt"), r"docs\readme.txt");
    }

    /// A path longer than `MAX_PATH` is **always** made verbatim.
    ///
    /// Only this check depends neither on a real file system nor on `longPathAware`. The
    /// development machine has `LongPathsEnabled=1`, so once the manifest declaration is in, the
    /// checks that touch the FS **stay green even without the conversion** (#1327). The
    /// gatekeeper that does not let the environment cover for it is placed here.
    #[test]
    fn paths_longer_than_max_path_are_always_converted() {
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(long.len() > 260, "precondition: exceeds MAX_PATH");
        assert!(
            text(&long).starts_with(r"\\?\C:\"),
            "a path beyond MAX_PATH is made verbatim"
        );

        let unc = format!(r"\\server\share\{}", "s".repeat(300));
        assert!(text(&unc).starts_with(r"\\?\UNC\server\share\"));
    }

    /// A folder name that is not valid UTF-16 (a lone surrogate) must not be lost (#1563).
    ///
    /// Going through `to_string_lossy()` midway during assembly replaces the surrogate with
    /// U+FFFD and hands Win32 **another path that does not exist**, i.e. a healthy folder looks
    /// gone.
    #[test]
    fn file_api_wide_keeps_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<lone surrogate>\sub`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x005C, 0x0073, 0x0075, 0x0062,
        ];
        let dir = OsString::from_wide(&raw);
        let got = file_api_wide(Path::new(&dir));

        let mut expected: Vec<u16> = r"\\?\".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        expected.push(0);
        assert_eq!(got, expected);
        assert!(
            !got.contains(&0xFFFD),
            "the replacement character must not be mixed in"
        );
    }

    /// Removes the NUL terminator and views it as a string (the `existing_item_wide` version).
    fn existing(p: &str) -> String {
        let w = existing_item_wide(Path::new(p));
        assert_eq!(w.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    fn pattern(p: &str) -> String {
        let w = existing_dir_enum_pattern(Path::new(p));
        assert_eq!(w.last(), Some(&0), "must be NUL-terminated");
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn enum_pattern_appends_the_wildcard_to_the_converted_path() {
        assert_eq!(pattern(r"C:\foo"), r"\\?\C:\foo\*");
        // Not added if it already ends with a separator (the root `C:\`).
        assert_eq!(pattern(r"C:\"), r"\\?\C:\*");
        assert_eq!(pattern(r"\\server\share"), r"\\?\UNC\server\share\*");
        // The wildcard is attached to a path that is not converted as well (independent of whether
        // it is converted).
        assert_eq!(pattern(r"C:\foo\.\bar"), r"C:\foo\.\bar\*");
        // A long path becomes a pattern after being converted.
        let long = format!(r"C:\{}", "s".repeat(300));
        assert!(pattern(&long).starts_with(r"\\?\C:\"));
        assert!(pattern(&long).ends_with(r"\*"));
    }

    /// The "point at that item" entry point always makes an abnormal name verbatim (#1719).
    ///
    /// **Read it as a pair with the default ([`file_api_wide`]).** If the default started
    /// converting as well, that would be a regression of #1198 (the `C:\foo.\bar` the user typed
    /// would no longer resolve to `C:\foo\bar`), so the same inputs are lined up and both are
    /// pinned.
    #[test]
    fn existing_item_wide_converts_abnormal_names_only() {
        // Trailing period / space: the default stays as it is, this entry point makes it verbatim.
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(existing(r"C:\foo\bar."), r"\\?\C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(existing("C:\\foo\\bar "), "\\\\?\\C:\\foo\\bar ");
        // The same when an ancestor has an abnormal name (the items under it cannot be reached
        // without passing through that ancestor).
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(existing(r"C:\foo.\bar"), r"\\?\C:\foo.\bar");
        assert_eq!(
            existing(r"\\server\share\foo.\bar"),
            r"\\?\UNC\server\share\foo.\bar"
        );

        // An ordinary path does not differ from the default by a single bit.
        for p in [
            r"C:\foo\bar",
            r"\\server\share\foo",
            r"C:\a.b\..c\d..e",
            r"C:\foo\CON.txt",
            r"docs\readme.txt",
        ] {
            assert_eq!(
                existing(p),
                text(p),
                "{p} is passed in the same form as the default"
            );
        }

        // `.` / `..` are path syntax. Converting them would remove the resolution of the ordinary
        // namespace (#1198).
        assert_eq!(existing(r"C:\foo\.\bar"), r"C:\foo\.\bar");
        assert_eq!(existing(r"C:\foo\..\bar"), r"C:\foo\..\bar");
        assert_eq!(existing(r"C:\foo\bar\.."), r"C:\foo\bar\..");
    }

    /// The enumeration pattern must also point at "that item" (#1719).
    ///
    /// If this goes back to the default conversion, `C:\dir\dotdir.\*` enumerates the neighboring
    /// `C:\dir\dotdir\*` — **no error occurs and the contents of another folder appear**
    /// (measured).
    #[test]
    fn enum_pattern_points_at_the_abnormal_directory_itself() {
        assert_eq!(pattern(r"C:\dir\dotdir."), r"\\?\C:\dir\dotdir.\*");
        assert_eq!(
            pattern("C:\\dir\\spacedir "),
            "\\\\?\\C:\\dir\\spacedir \\*"
        );
        assert_eq!(pattern(r"C:\dir\CON"), r"\\?\C:\dir\CON\*");
        // The same when opening a folder whose ancestor has an abnormal name.
        assert_eq!(pattern(r"C:\dotdir.\sub"), r"\\?\C:\dotdir.\sub\*");
    }

    #[test]
    fn strip_verbatim_prefix_restores_the_ordinary_form() {
        fn strip(p: &str) -> String {
            let units: Vec<u16> = p.encode_utf16().collect();
            String::from_utf16_lossy(&strip_verbatim_prefix(&units))
        }
        assert_eq!(strip(r"\\?\C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\?\UNC\server\share\foo"), r"\\server\share\foo");
        // Anything not verbatim is left alone.
        assert_eq!(strip(r"C:\foo\bar"), r"C:\foo\bar");
        assert_eq!(strip(r"\\server\share\foo"), r"\\server\share\foo");
        assert_eq!(strip(""), "");
    }

    /// What the shell cannot address (#1706).
    ///
    /// **The granularity is the point** — `CON` cannot be addressed but `CON.txt` can (measured:
    /// once an extension is attached, kernel32, the shell and `IFileOperation` all treat it as an
    /// ordinary file). If this were decided by "the stem is a reserved name", even items that can
    /// be handled normally would fall to the non-shell route, and both sending to the Recycle Bin
    /// and shell notifications would be lost for no reason.
    #[test]
    fn shell_unaddressable_names_are_the_measured_set() {
        use std::ffi::OsString;

        for name in [
            // Trailing period / space (dropped by the ordinary namespace)
            "dot.", "space ", "a..", "a  ", "CON.", "CON ",
            // Bare reserved device names (case does not matter)
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "COM9", "LPT1", "LPT9",
            // Bare console and superscript-digit device names (#3252; the shell refuses them
            // like `CON`)
            "CONIN$", "conout$", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³",
        ] {
            assert!(
                !is_shell_addressable(&OsString::from(name)),
                "{name:?} cannot be addressed by the shell"
            );
        }

        for name in [
            "normal.txt",
            // A reserved name + an extension is an ordinary file
            "CON.txt",
            "con.TXT",
            "PRN.txt",
            "COM1.log",
            "CONIN$.txt",
            "COM¹.txt",
            // A trailing non-ASCII space is part of the name, not trimmed (#3252 review P2)
            "CON\u{3000}",
            "COM1\u{3000}",
            // Merely **contains** a reserved name
            "CONTACT",
            "COM10",
            "COM0",
            "LPT0",
            "CONSOLE",
            "LPT",
            // A period / space in the middle of a name
            "a.b",
            "a b",
            ".hidden",
            "..leading",
        ] {
            assert!(
                is_shell_addressable(&OsString::from(name)),
                "{name:?} can be addressed normally"
            );
        }
    }

    /// If an ancestor has an abnormal name, what is under it cannot be addressed by the shell
    /// either. `.` / `..` are path syntax, not names.
    #[test]
    fn unaddressable_component_looks_at_every_segment() {
        for path in [
            r"C:\dir\dot.",
            r"C:\dot.\child.txt",
            r"C:\dir\CON",
            r"C:\CON\child.txt",
            "C:\\dir\\space ",
        ] {
            assert!(
                has_shell_unaddressable_component(Path::new(path)),
                "{path} contains an abnormal name"
            );
        }
        for path in [
            r"C:\dir\normal.txt",
            r"C:\dir\CON.txt",
            // A relative component is path syntax. Making it true would drop an ordinary path to
            // the exact route.
            r"C:\foo\.\bar",
            r"C:\foo\..\bar",
            r"C:\foo\bar\..",
        ] {
            assert!(
                !has_shell_unaddressable_component(Path::new(path)),
                "{path} does not contain an abnormal name"
            );
        }
    }

    /// `exact_wide` converts what [`file_api_wide`] **deliberately does not convert** (#1706).
    ///
    /// That this is the only difference between the two entry points is pinned by lining up the
    /// same inputs. If the default side (`file_api_wide`) started converting as well, that would
    /// be a regression of #1198, so both are looked at at once.
    #[test]
    fn exact_wide_converts_what_file_api_wide_leaves_alone() {
        fn exact(p: &str) -> String {
            let w = exact_wide(Path::new(p));
            assert_eq!(w.last(), Some(&0), "must be NUL-terminated");
            String::from_utf16_lossy(&w[..w.len() - 1])
        }

        // Only the exact side makes a trailing period / space verbatim.
        assert_eq!(text(r"C:\foo\bar."), r"C:\foo\bar.");
        assert_eq!(exact(r"C:\foo\bar."), r"\\?\C:\foo\bar.");
        assert_eq!(text("C:\\foo\\bar "), "C:\\foo\\bar ");
        assert_eq!(exact("C:\\foo\\bar "), "\\\\?\\C:\\foo\\bar ");
        assert_eq!(text(r"C:\foo.\bar"), r"C:\foo.\bar");
        assert_eq!(exact(r"C:\foo.\bar"), r"\\?\C:\foo.\bar");
        assert_eq!(exact(r"\\server\share\foo."), r"\\?\UNC\server\share\foo.");

        // Reserved names are converted on the default side as well from the start (they do not hit
        // `relies_on_win32_normalization`).
        assert_eq!(text(r"C:\foo\CON"), r"\\?\C:\foo\CON");
        assert_eq!(exact(r"C:\foo\CON"), r"\\?\C:\foo\CON");

        // What cannot be converted (relative, already verbatim) stays as it is even for exact.
        assert_eq!(exact(r"docs\readme.txt"), r"docs\readme.txt");
        assert_eq!(exact(r"\\?\C:\foo."), r"\\?\C:\foo.");
    }

    /// `exact_path` returns the same form as `exact_wide` as a `PathBuf` (to hand to `std::fs`).
    ///
    /// **Do not pass the ordinary form to `std::fs` as it is** — `File::create(r"C:\dir\dot.")`
    /// succeeds, but what gets created is `dot` (measured). Without the conversion, it is not the
    /// item you want to delete but **another, normalized name** that gets touched.
    #[test]
    fn exact_path_is_the_form_std_fs_needs() {
        assert_eq!(
            exact_path(Path::new(r"C:\foo\bar.")),
            PathBuf::from(r"\\?\C:\foo\bar.")
        );
        assert_eq!(
            exact_path(Path::new("C:\\foo\\bar ")),
            PathBuf::from("\\\\?\\C:\\foo\\bar ")
        );
        // No NUL terminator is mixed in (if it stays in the `PathBuf`, the path does not exist).
        let p = exact_path(Path::new(r"C:\foo\bar."));
        assert!(!p.to_string_lossy().contains('\0'), "{p:?}");
    }

    /// `existing_item_path` returns the same choice as `existing_item_wide` as a `PathBuf` (#1727).
    ///
    /// **Read it as a pair with `exact_path`.** If this one were also made verbatim across the
    /// board, a read through `std::fs` (`read_timestamps`) would miss "paths the ordinary
    /// namespace can resolve" such as `C:\foo.\bar` — a regression of #1198. Only abnormal names
    /// must fall to the exact side.
    #[test]
    fn existing_item_path_is_the_selection_in_pathbuf_form() {
        // Abnormal names are verbatim (the same form as `exact_path`).
        for p in [
            r"C:\foo\bar.",
            "C:\\foo\\bar ",
            r"C:\foo.\bar",
            r"C:\foo\CON",
        ] {
            assert_eq!(
                existing_item_path(Path::new(p)),
                exact_path(Path::new(p)),
                "{p:?} must become the form that points at the name itself"
            );
        }
        // A path that depends on the resolution of the ordinary namespace stays default (not
        // converted).
        assert_eq!(
            existing_item_path(Path::new(r"C:\foo\.\bar")),
            PathBuf::from(r"C:\foo\.\bar")
        );
        // An ordinary path becomes the verbatim form that supports long paths.
        assert_eq!(
            existing_item_path(Path::new(r"C:\foo\bar")),
            PathBuf::from(r"\\?\C:\foo\bar")
        );
        // No NUL terminator is mixed in (if it stays in the `PathBuf`, the path does not exist).
        let p = existing_item_path(Path::new(r"C:\foo\bar."));
        assert!(!p.to_string_lossy().contains('\0'), "{p:?}");
    }

    /// Neither the check nor the conversion may break a lone surrogate (#1563).
    #[test]
    fn abnormal_name_checks_keep_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // A name that is a single lone surrogate. The end is neither a period, a space nor a
        // reserved name.
        let name = OsString::from_wide(&[0xD800]);
        assert!(is_shell_addressable(&name));

        // A lone surrogate + a trailing period is an abnormal name. The surrogate must remain
        // after the conversion.
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x002E]; // `C:\<surrogate>.`
        let path = OsString::from_wide(&raw);
        assert!(has_shell_unaddressable_component(Path::new(&path)));
        let got = exact_wide(Path::new(&path));
        assert!(
            !got.contains(&0xFFFD),
            "the replacement character must not be mixed in"
        );
        assert!(got.contains(&0xD800), "the surrogate must remain");
    }

    /// Convert → strip must return to the original (the round trip of the "do not leak" side).
    #[test]
    fn conversion_round_trips_back_to_the_input() {
        for p in [
            r"C:\foo\bar",
            r"\\server\share\foo",
            r"C:\foo\.\bar",
            r"C:\foo\bar.",
        ] {
            let mut wide = file_api_wide(Path::new(p));
            wide.pop(); // NUL
            let back = String::from_utf16_lossy(&strip_verbatim_prefix(&wide));
            assert_eq!(back, p, "{p} returns to the original in the round trip");
        }
    }

    /// [`short_path`] answers only for what exists and does not leak `\\?\` (#1413).
    ///
    /// **It does not verify the short name itself.** 8.3 generation can be disabled per volume,
    /// and when it is, `GetShortPathNameW` does not fail and returns the parts that need no
    /// shortening as they are (measured 2026-08-28: `C:\Windows\System32\drivers\etc\hosts` is
    /// identical to the input, `C:\Program Files` becomes `C:\PROGRA~1`). Pinning the spelling in
    /// the expectation would make a test that merely measures the volume setting of the test
    /// machine. What is bound here is limited to **the two things this function declares it
    /// guarantees** — `None` for what does not exist, and no `\\?\` on the form it returns.
    #[test]
    fn short_path_answers_only_for_existing_items_and_never_leaks_verbatim() {
        let dir = tempfile::TempDir::new().expect("temporary directory");
        // A name long enough to collapse to 8.3 (becomes something like `LONGDI~1` if generation
        // is enabled).
        let long = dir.path().join("long directory name");
        std::fs::create_dir(&long).expect("create");

        let got = short_path(&long).expect("it exists, so it can be obtained");
        let text = got.to_string_lossy();
        assert!(
            !text.starts_with(r"\\?\"),
            "must return to the form the app holds (do not leak `\\\\?\\`): {text}"
        );
        assert!(
            text.to_ascii_uppercase().ends_with(
                &long
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_ascii_uppercase()
            ) || text.contains('~'),
            "must be either the long form as it is or the short form: {text}"
        );

        assert!(
            short_path(&long.join("no-such-child")).is_none(),
            "a path that does not exist gives None"
        );
    }
}
