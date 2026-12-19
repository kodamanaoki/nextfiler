use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::AppError;
use crate::domain::file_system::NameEquivalence;
use crate::domain::file_system::{FileItem, FileType, ListingSink, is_transparent_reparse_tag};
use crate::domain::virtual_path::is_under_wsl_share;
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::win32_path;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, GetLastError, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileCaseSensitiveInfo, FindClose, FindFirstFileW, FindNextFileW, GetDriveTypeW,
    GetFileAttributesW, GetFileInformationByHandleEx, GetLogicalDrives, GetLongPathNameW,
    INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows::Win32::System::SystemServices::FILE_CS_FLAG_CASE_SENSITIVE_DIR;
use windows::core::{Owned, PCWSTR};

/// Expands 8.3 short names to long names with Win32's GetLongPathNameW. The drive letter is
/// aligned to uppercase. On failure, such as when the path does not exist, the input is
/// returned as it is.
///
/// **This is not conversion to the real case spelling** (#2264). What `GetLongPathNameW`
/// replaces with the real spelling is **only the components that matched as a short name**; a
/// component that matched as a long name is returned in the input's spelling (measured:
/// `c:\tmp\nfcase2260` → `c:\tmp\nfcase2260`, `C:\TMP\NFCASE2260` → `C:\tmp\NFCASE2260`). If the
/// real spelling is needed, use [`real_case_path`].
///
/// **Strips `\\?\` from the return value** (#1327). If a verbatim path is passed,
/// `GetLongPathNameW` returns it still verbatim (measured: for a 300-character directory the
/// return value is 304 characters). The return value of this function flows through the app as
/// `FileItem.path` and display paths, so mixing the prefix into it makes **the same folder a
/// different string depending on the route**.
pub fn get_long_path_name(path: &Path) -> PathBuf {
    try_long_path_name(path).unwrap_or_else(|| path.to_path_buf())
}

/// The body of [`get_long_path_name`]. `None` if `GetLongPathNameW` fails (= the path does not
/// exist or cannot be reached).
fn try_long_path_name(path: &Path) -> Option<PathBuf> {
    // The subject is "an existing item the app holds", so `existing_item_wide` (#1719). With the
    // default conversion, `C:\dir\dotdir.` would resolve to the neighboring `dotdir` and return
    // **the spelling of a different folder**.
    let path_wide = win32_path::existing_item_wide(path);
    let mut result = unsafe {
        // Passing None returns the required buffer size (including the null terminator)
        let needed = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), None);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        let written = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), Some(&mut buf));
        if written == 0 || written >= needed {
            return None;
        }
        buf.truncate(written as usize);
        win32_path::strip_verbatim_prefix(&buf)
    };
    // GetLongPathNameW does not change the casing of the drive letter, so the head of a path in
    // the "X:\" form is normalized to uppercase.
    uppercase_drive_letter(&mut result);
    Some(PathBuf::from(OsString::from_wide(&result)))
}

/// Fixes a path to its real spelling on the file system (case, expansion of 8.3 short names)
/// (#2264).
///
/// After expanding 8.3 with [`get_long_path_name`], it looks up the name components one by one
/// with `FindFirstFileW` and replaces them with the name recorded in the directory entry
/// (`cFileName`).
///
/// - **It keeps the location of links.** `FindFirstFileW` returns the entry of the link itself,
///   so a path that goes through a junction or a symbolic link stays with the link's name. This
///   is why `GetFinalPathNameByHandleW` is not used (it resolves even the links in the middle
///   and returns the path of the link target).
/// - **If `GetLongPathNameW` fails, it returns the input as it is and does not look up the
///   components.** It does not pile up as many queries as there are components for a missing
///   path or an unreachable share (on an unreachable NAS each one waits tens of seconds). It
///   also does not fix only the first half of a path that exists partway.
/// - The components are passed to `FindFirstFileW` **as a pattern**, but input containing
///   wildcards (`*` `?` `<` `>` `"`) does not get this far. By the time `GetLongPathNameW`
///   succeeds, all components are confirmed to be names that exist, and those characters do not
///   appear in file names. On top of that, the replacement is made **only when the returned name
///   matches the original name apart from case**.
/// - In a case-sensitive directory (`fsutil file setCaseSensitiveInfo`), where same names
///   differing only in case coexist, each of the two spellings is returned as it is, and a
///   spelling that does not exist is not corrected (measured in #3376; creating such a
///   directory does not need administrator rights).
/// - A component that could not be looked up (insufficient permissions and the like) is left in
///   its original spelling and processing moves on. The server name and share name of a UNC path
///   and the root of a drive are not touched.
///
/// Since it queries per component, **do not call it on the UI thread** (over SMB each component
/// is a round trip).
pub fn real_case_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let Some(long) = try_long_path_name(path) else {
        return path.to_path_buf();
    };
    let mut components = long.components().peekable();
    let mut rebuilt = PathBuf::new();
    // Push the leading Prefix / RootDir as they are (a drive root or `\\server\share` cannot be
    // looked up).
    while let Some(c) =
        components.next_if(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        rebuilt.push(c.as_os_str());
    }
    let names: Vec<&std::ffi::OsStr> = match components
        .map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
    {
        Some(names) => names,
        // A path with `.` / `..` remaining is not rebuilt (what it points at is not decided
        // here).
        None => return long,
    };
    for name in names {
        use std::os::windows::ffi::OsStrExt;
        rebuilt.push(name);
        let original: Vec<u16> = name.encode_wide().collect();
        if let Some(actual) = find_entry_name(&rebuilt)
            && actual != original
            && crate::infrastructure::path_identity::same_wide(&actual, &original)
        {
            rebuilt.set_file_name(OsString::from_wide(&actual));
        }
    }
    rebuilt
}

/// The name recorded in the directory entry for the last item of `path` (kept as UTF-16).
fn find_entry_name(path: &Path) -> Option<Vec<u16>> {
    // As with `get_item`, an abnormal name is looked up in a form that points at the name itself
    // (#1706 / #1719).
    let path_wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();
    // SAFETY: `path_wide` is a null-terminated UTF-16 sequence and `find_data` is a valid write
    // destination.
    unsafe {
        let handle = FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data).ok()?;
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let _ = FindClose(handle);
    }
    let len = find_data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(find_data.cFileName.len());
    Some(find_data.cFileName[..len].to_vec())
}

/// Aligns the drive letter in the `X:\…` form to uppercase (touching only the first element,
/// kept as UTF-16).
///
/// It does not go through `String` so that a name containing a lone surrogate does not collapse
/// to U+FFFD here (#1563). The drive letter and `:` are both ASCII, so it can be decided by
/// looking at the first 2 elements of the UTF-16 (it does not collide with half of a surrogate
/// pair).
fn uppercase_drive_letter(path: &mut [u16]) {
    if path.len() >= 2
        && path[1] == u16::from(b':')
        && let Ok(letter) = u8::try_from(path[0])
        && letter.is_ascii_alphabetic()
    {
        path[0] = u16::from(letter.to_ascii_uppercase());
    }
}

/// The number of entries handed over per `sink.push_batch`. A granularity at which even a huge
/// directory can be shown incrementally without waiting for the whole scan to finish, and
/// cancellation can be checked at batch boundaries.
const LISTING_BATCH_SIZE: usize = 256;

/// Whether a `FindFirstFileW` failure means "nothing matched".
///
/// **This is different from "the path does not exist".** `FindFirstFileW` returns the same code
/// for a drive root (measured: `FindFirstFileW(r"C:\")` gives `ERROR_FILE_NOT_FOUND`. #1620) and
/// for a path that exists but matches the pattern not even once. To declare absence, it must be
/// confirmed up to the point where [`try_exists`] answers `Ok(false)`.
///
/// The point is that the comparison goes through [`win32_error_codes::win32_code`]; formerly
/// this compared `e.code().0 as u32` with `2` / `3`. What `Error::code()` returns is an HRESULT
/// (`0x80070002` / `0x80070003`), so **that comparison was always false**, and both the
/// [`AppError::PathNotFound`] branch and the "empty directory" branch were entirely dead
/// (#1673).
fn is_no_match(error: &windows::core::Error) -> bool {
    matches!(
        win32_error_codes::win32_code(error),
        Some(code) if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0
    )
}

/// Maps a failure that fell outside the classification to [`AppError::Io`].
///
/// When a Win32 code can be obtained, the [`std::io::Error`] is built **from it**. Up to
/// windows-rs 0.62, simply `into()`-ing a `windows::core::Error` kept the HRESULT as the OS error
/// number and the user saw a value like `os error -2147024891` (the symptom of #1673 was this
/// form). Since 0.101 the conversion unwraps FACILITY_WIN32 itself, but the code is still taken
/// from [`win32_error_codes::win32_code`] so that the classification does not depend on the
/// conversion of the crate version in use.
fn to_io_error(error: &windows::core::Error) -> AppError {
    match win32_error_codes::win32_code(error) {
        Some(code) => AppError::Io(std::io::Error::from_raw_os_error(code as i32)),
        None => AppError::Io(error.clone().into()),
    }
}

/// Closes out a listing where `FindFirstFileW` failed.
///
/// It is called from two routes, `Err` and `INVALID_HANDLE_VALUE`. **If the decision is split
/// into two places, fixing only one of them still leaves the check green**, so it is gathered
/// into one (#1673).
fn finish_failed_listing(
    error: &windows::core::Error,
    path: &Path,
    batch: Vec<FileItem>,
    sink: &mut dyn ListingSink,
) -> Result<(), AppError> {
    if is_no_match(error) {
        // The decision of absence is made with [`try_exists`]. `Path::exists()` resolves in the
        // ordinary namespace, so even though the listing says "there is no folder of that name"
        // it **looks at the neighbor and answers "exists"** — `C:\foo.\bar` resolves to the
        // existing `C:\foo\bar`, and the symptom is "a nonexistent folder opens as an empty
        // folder" (#1719).
        return finish_no_match_listing(error, path, try_exists(path), batch, sink);
    }
    // An empty removable / optical drive is "no disk", not an I/O failure (#3000)
    if let Some(code) = win32_error_codes::win32_code(error)
        && let Some(e) = not_ready_error(code, path, drive_type_of_root)
    {
        return Err(e);
    }
    // Other errors (access denied and the like) are returned as errors
    Err(to_io_error(error))
}

/// `GetDriveTypeW` value of a removable drive.
const DRIVE_REMOVABLE: u32 = 2;
/// `GetDriveTypeW` value of an optical drive.
const DRIVE_CDROM: u32 = 5;

/// The drive root of `path` in its plain form (`D:\`, also for `\\?\D:\...`), or `None` for a
/// UNC path or a path without a drive letter.
fn drive_root(path: &Path) -> Option<String> {
    let std::path::Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    match prefix.kind() {
        std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => {
            Some(format!("{}:\\", char::from(letter).to_ascii_uppercase()))
        }
        _ => None,
    }
}

/// `GetDriveTypeW` of a drive root. It does not touch the media.
fn drive_type_of_root(root: &str) -> u32 {
    unsafe { GetDriveTypeW(&windows::core::HSTRING::from(root)) }
}

/// Whether the drive root `root` (`D:\`) can be entered without the user inserting media (#3046).
///
/// Only a removable or optical drive is asked; every other type answers `true` without any I/O —
/// a disconnected NAS can block for tens of seconds, and this runs on the UI thread. The media
/// check itself is `IOCTL_STORAGE_CHECK_VERIFY2` on the volume device (access 0, so the file
/// system is not mounted), measured at under 1 ms (`ERROR_NOT_READY`) on an empty DVD drive.
/// A removable drive (card reader) goes through the same query but has not been measured: if its
/// volume device cannot be opened while empty, the answer is `true` and the cycle stops there as
/// before (the navigation reports "no media").
pub(crate) fn drive_root_ready(root: &str) -> bool {
    drive_ready_with(root, drive_type_of_root, media_present)
}

/// The rule of [`drive_root_ready`] with the drive-type lookup and the media check as parameters.
fn drive_ready_with(
    root: &str,
    drive_type: impl FnOnce(&str) -> u32,
    media_check: impl FnOnce(&str) -> bool,
) -> bool {
    if !matches!(drive_type(root), DRIVE_REMOVABLE | DRIVE_CDROM) {
        return true;
    }
    media_check(root)
}

/// Asks the device of the drive root `root` whether media is present. Only `ERROR_NOT_READY`
/// counts as "no media"; failing to open the device or any other error answers `true`, leaving
/// the report to the navigation that follows (the same error as entering the drive directly).
fn media_present(root: &str) -> bool {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::IOCTL_STORAGE_CHECK_VERIFY2;
    use windows::core::{HSTRING, Owned};

    let device = HSTRING::from(format!(r"\\.\{}", root.trim_end_matches('\\')));
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        // SAFETY: `device` is NUL-terminated and outlives the call. Access 0 neither reads nor
        // writes the media, and the handle is owned (and closed) by `Owned`.
        let Ok(handle) = (unsafe {
            CreateFileW(
                &device,
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }) else {
            return true;
        };
        let handle = unsafe { Owned::new(handle) };
        let mut returned = 0u32;
        // SAFETY: no input or output buffer; a synchronous call (no OVERLAPPED).
        let result = unsafe {
            DeviceIoControl(
                *handle,
                IOCTL_STORAGE_CHECK_VERIFY2,
                None,
                0,
                None,
                0,
                Some(&mut returned),
                None,
            )
        };
        match result {
            Ok(()) => true,
            Err(e) => e.code() != ERROR_NOT_READY.to_hresult(),
        }
    })
}

/// Maps `ERROR_NOT_READY` on a removable / optical drive to [`AppError::NoMediaInDrive`] (#3000).
///
/// The whole decision is here, so the caller only supplies the Win32 code and the way to read the
/// drive type (asked only for `ERROR_NOT_READY` on a drive-letter path). A disconnected mapped NAS
/// also returns `ERROR_NOT_READY`, so only `DRIVE_REMOVABLE` and `DRIVE_CDROM` count; everything
/// else stays an I/O error (`None`).
fn not_ready_error(
    code: u32,
    path: &Path,
    drive_type: impl FnOnce(&str) -> u32,
) -> Option<AppError> {
    if code != ERROR_NOT_READY.0 {
        return None;
    }
    let root = drive_root(path)?;
    matches!(drive_type(&root), DRIVE_REMOVABLE | DRIVE_CDROM)
        .then(|| AppError::NoMediaInDrive(root))
}

/// Closes out a listing that ended in "no match", with the answer `presence` of the path
/// existence check (#2140).
///
/// `PathNotFound` is read upstream as "certainly absent", so it is declared only when `Ok(false)`
/// (= `Missing`). `Err` (undecidable; a momentary NAS drop and the like) is returned as the
/// listing's own error — if this were lumped as "anything other than `Ok(false)` is an empty
/// directory", a momentary drop would become the silent result "an empty folder with only `..`
/// opened normally" (the appearance #1719 eliminated; self-review high).
///
/// The existence check is made an argument because an `Err` cannot be produced on a real file
/// system (the "no match" of `FindFirstFileW` and the failure of `GetFileAttributesW` would have
/// to diverge between the 2 calls).
fn finish_no_match_listing(
    error: &windows::core::Error,
    path: &Path,
    presence: Result<bool, AppError>,
    batch: Vec<FileItem>,
    sink: &mut dyn ListingSink,
) -> Result<(), AppError> {
    match presence {
        Ok(false) => Err(AppError::PathNotFound(path.display().to_string())),
        Err(_) => Err(to_io_error(error)),
        Ok(true) => {
            // Empty directory: hand over only the accumulated ".." and complete
            sink.push_batch(batch);
            Ok(())
        }
    }
}

pub fn list_directory(
    path: &Path,
    sink: &mut dyn ListingSink,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    // When called with a drive-relative path (`X:`), the enumeration pattern is `X:\*`
    // (root-absolute) while the item paths become `X:name` (drive-relative), and the
    // interpretation diverges inside the listing. Only paths that have a prefix (drive letter /
    // UNC) are normalized, to unify the interpretation (#958).
    //
    // A relative path without a prefix (`.` / `..` / `..\foo`) means "relative to the process's
    // current directory", and the `.` / `..` resolution of `normalize_path_buf` would lose that
    // base (`..\foo` → `foo`). It is passed through untouched.
    let path = match path.components().next() {
        Some(std::path::Component::Prefix(_)) => {
            crate::domain::virtual_path::normalize_path_buf(path)
        }
        _ => path.to_path_buf(),
    };

    // Validate each component of the path (it opens a place that already exists, so it does not
    // reject by the form of the name. #1706)
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy())?;
        }
    }

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    let mut batch: Vec<FileItem> = Vec::with_capacity(LISTING_BATCH_SIZE);

    if let Some(parent) = path.parent() {
        batch.push(FileItem::new(
            "..".to_string(),
            parent.to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        ));
    }

    // The enumeration pattern (`<dir>\*`) is built as UTF-16. If a `String` is put in between, a
    // lone surrogate on the folder-name side makes it enumerate a directory that does not exist
    // (#1563). The `\\?\` is added because `FindFirstFileW` gives `ERROR_PATH_NOT_FOUND` for a
    // folder beyond `MAX_PATH` (#1327), and to avoid **the neighbor's contents being returned**
    // for a folder with an abnormal name (#1719). **Item paths are built from the `path` before
    // conversion**, so the prefix does not appear in the listing.
    let pattern_wide = win32_path::existing_dir_enum_pattern(&path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        // Every access to the media runs under `SEM_FAILCRITICALERRORS`, so a card reader with no
        // card fails with `ERROR_NOT_READY` instead of raising the OS "insert a disk" dialog
        // (#3000).
        let first =
            crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                FindFirstFileW(PCWSTR(pattern_wide.as_ptr()), &mut find_data)
            });
        let handle = match first {
            Ok(h) => h,
            Err(e) => return finish_failed_listing(&e, &path, batch, sink),
        };

        if handle == INVALID_HANDLE_VALUE {
            let e = windows::core::Error::from_thread();
            return finish_failed_listing(&e, &path, batch, sink);
        }

        loop {
            let len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name_wide = &find_data.cFileName[0..len];
            // The display name is a `String` (a name that is not valid UTF-16 becomes U+FFFD), but
            // the path is built **from the original UTF-16, not from the display name**. A path
            // via `String` would not exist, and every operation on that item would fail (#1563).
            let name = String::from_utf16_lossy(name_wide);

            if name != "." && name != ".." {
                let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_reparse_point = (find_data.dwFileAttributes
                    & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                    != 0;

                let file_type = classify_file_type(
                    is_directory,
                    is_reparse_point,
                    find_data.dwReserved0,
                    &name,
                );

                let size =
                    ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
                let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
                // The creation time (#1500) is already carried in the same `WIN32_FIND_DATAW`, so
                // no extra I/O or handle is needed. If unset on FAT and the like, 0 is stored and
                // `filetime_to_system_time` returns `None`.
                let created = filetime_to_system_time(find_data.ftCreationTime);
                let full_path = path.join(OsString::from_wide(name_wide));
                // The reparse tag (#1481) is taken from the same `WIN32_FIND_DATAW.dwReserved0`
                // without extra I/O. It is a valid value only when the reparse attribute is set.
                let reparse_tag = if is_reparse_point {
                    find_data.dwReserved0
                } else {
                    0
                };

                batch.push(
                    FileItem::new(
                        name,
                        full_path,
                        file_type,
                        size,
                        last_modified,
                        find_data.dwFileAttributes,
                    )
                    .with_created(created)
                    .with_reparse_tag(reparse_tag),
                );

                // When a batch fills, deliver it incrementally. Check for cancellation at the
                // boundary, and if set, abort after FindClose.
                if batch.len() >= LISTING_BATCH_SIZE {
                    if is_cancelled() {
                        let _ = FindClose(handle);
                        return Err(AppError::OperationCancelled);
                    }
                    sink.push_batch(std::mem::take(&mut batch));
                    batch.reserve(LISTING_BATCH_SIZE);
                }
            }

            // Under the same error mode as the first access: a card pulled out mid-listing must
            // not raise the OS dialog either.
            let next =
                crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                    FindNextFileW(handle, &mut find_data)
                });
            if next.is_err() {
                break;
            }
        }
        let _ = FindClose(handle);
    }

    if is_cancelled() {
        return Err(AppError::OperationCancelled);
    }
    sink.push_batch(batch);
    Ok(())
}

/// The 3 values for whether a path exists (#1198). A type for separating "absent" from "unknown".
///
/// The use of the existence check is **detecting external deletion** (#552), and `Missing`
/// leads directly to the irreversible action "fold the displayed folder and jump to an
/// ancestor". Being thrown out by a mere momentary network drop would be intolerable, so
/// `Missing` is **only when it is known for certain to be absent**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPresence {
    /// Exists (including "cannot be opened but exists", such as access denied).
    Present,
    /// Certainly absent. See [`presence_from_error`] for the sorting.
    Missing,
    /// Cannot be decided (network disconnection, share disappearance, timeout, etc.). **Treated
    /// as the exists side.**
    Unknown,
}

impl PathPresence {
    /// Whether it is "certainly absent". The fallback may be triggered only when this is true.
    pub fn is_missing(self) -> bool {
        self == PathPresence::Missing
    }
}

/// Sorts a `GetFileAttributesW` failure code into [`PathPresence`] (#1198).
///
/// It is a pure function that does not call the Win32 API, so that a classification mistake can
/// be caught by a unit test. If this is lax, the result is either "being thrown out of the
/// displayed folder by a mere momentary network drop" or, conversely, "continuing to show
/// debris although it is truly gone".
pub(crate) fn presence_from_error(code: u32) -> PathPresence {
    use windows::Win32::Foundation::{ERROR_INVALID_DRIVE, ERROR_INVALID_NAME};
    // Only codes that can assert "nothing of that name exists" become Missing.
    // ERROR_INVALID_DRIVE means the drive itself is not assigned (the mapping was released) =
    // there is no point in continuing to show it, so it is on the Missing side.
    //
    // All the rest are Unknown = **the exists side**. A network disconnection
    // (ERROR_BAD_NETPATH / ERROR_NETNAME_DELETED / ERROR_SEM_TIMEOUT, etc.) may be just the other
    // end being down with the share not gone, and if we jumped away we could not come back on
    // recovery. Access denied and sharing violation are "cannot be opened but exists". Unknown
    // codes are treated the same, falling to the safe side.
    if code == ERROR_FILE_NOT_FOUND.0
        || code == ERROR_PATH_NOT_FOUND.0
        || code == ERROR_INVALID_NAME.0
        || code == ERROR_INVALID_DRIVE.0
    {
        PathPresence::Missing
    } else {
        PathPresence::Unknown
    }
}

/// Calls `GetFileAttributesW` in a form that points at the name itself (#1706 / #1719 / #2140).
///
/// The selection (`exact_wide` for an abnormal name, `file_api_wide` otherwise; beyond
/// `MAX_PATH` it is made `\\?\` on the `file_api_wide` side) is unified in
/// [`win32_path::existing_item_wide`]. Success is `Ok(attributes)`, failure is
/// `Err(GetLastError)`. It may involve unready media or a disconnected network drive, so it is
/// wrapped in [`with_fail_critical_errors`]
/// ([`crate::infrastructure::drives_root_filesystem::with_fail_critical_errors`]).
fn probe_attributes(path: &Path) -> Result<u32, u32> {
    let wide = win32_path::existing_item_wide(path);
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES {
            Ok(attrs)
        } else {
            Err(unsafe { GetLastError() }.0)
        }
    })
}

/// Converts the result of [`probe_attributes`] into a form where only "confirmed absent" is
/// folded into `false` (#2140).
///
/// `Err` means "unknown" — only the side that folds into `bool` ([`exists`]) turns it into
/// `false`. If `Unknown` were folded into `Ok(false)` here, a momentary NAS drop would turn into
/// "path not found", and the Undo target check (`targets_present`) and the tag sweep would
/// mistake it for "no entity" (the very defect of #2140).
pub(crate) fn exists_from_probe(probe: Result<u32, u32>) -> Result<bool, AppError> {
    match probe {
        Ok(_) => Ok(true),
        Err(code) => match presence_from_error(code) {
            PathPresence::Present => Ok(true),
            PathPresence::Missing => Ok(false),
            PathPresence::Unknown => {
                Err(AppError::Io(std::io::Error::from_raw_os_error(code as i32)))
            }
        },
    }
}

/// Checks whether a path exists with **`GetFileAttributesW`** (#1198).
///
/// # Do not use `Path::exists()` (measured)
///
/// `Path::exists()` is `std::fs::metadata` = it **opens a handle with `CreateFileW`**, so over
/// SMB it is real I/O. In a measurement that hit a real mapped network drive (`\\NAS\Share`
/// assigned to `L:`) 25 times at 1-second intervals, where it is normally 2 to 3 ms it blocked
/// periodically at **13.5s / 20.4s / 27.3s / 47.6s**. Making the same check with
/// `GetFileAttributesW` (an attribute query that does not open a handle), **all samples were
/// under 1 ms**. The existence check of the displayed folder (#552) runs on the UI thread from a
/// 1-second-period `WM_TIMER`, so with the former the app would freeze for tens of seconds
/// (#1198).
///
/// It may involve unready media or a disconnected network drive, so it is wrapped in
/// [`with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// (without wrapping, an "insert a disk" dialog appears / it blocks for a long time).
/// The error mode is a **per-thread** setting, so it must be wrapped inside the calling thread
/// ([`probe_attributes`] takes care of it).
///
/// A path beyond `MAX_PATH`(260) (without `\\?\` it turns into err=3 = `Missing`. #1198 /
/// #1327) and an abnormal name (trailing period / space. #1719) are taken care of, including the
/// selection of the form, by [`win32_path::existing_item_wide`].
pub fn path_presence(path: &Path) -> PathPresence {
    match probe_attributes(path) {
        Ok(_) => PathPresence::Present,
        Err(code) => presence_from_error(code),
    }
}

/// Checks whether a path really exists, in a form that **returns the unknown case as `Err`**
/// (#2140).
///
/// The `LocalFileSystem`-side implementation of
/// [`FileSystem::try_exists`](crate::domain::file_system::FileSystem::try_exists). If a
/// momentary NAS drop (`ERROR_BAD_NETPATH`(53) / `ERROR_NETNAME_DELETED`(64) /
/// `ERROR_BAD_NET_NAME`(67) / `ERROR_SEM_TIMEOUT`(121), etc.) were folded into `Ok(false)`,
/// `targets_present` would permanently discard records of the Undo history, and the tag sweep
/// would count tags that should become visible once the connection returns as "no entity" and
/// throw them away (#2140).
///
/// A path containing a component that does not hold as a path (forbidden characters, control
/// characters) is not queried and returns `Ok(false)`. **An abnormal name (trailing period /
/// space, reserved device name) is not rejected here** (#1706). If it answered "absent" for
/// something that exists, every operation on that item would collapse upstream from the
/// premise.
pub fn try_exists(path: &Path) -> Result<bool, AppError> {
    let has_invalid_component = path.components().any(|component| {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy()).is_err()
        } else {
            false
        }
    });

    if has_invalid_component {
        return Ok(false);
    }
    exists_from_probe(probe_attributes(path))
}

/// Whether a path really exists. A compatibility form that folds the `Err` (undecidable) of
/// [`try_exists`] into `false`.
///
/// Most callers (checking whether a write destination is free, generating a unique name, etc.)
/// only perform actions that are reversible even if "unknown" is rounded to the "absent" side,
/// so `bool` is fine — only the side that performs an action that cannot be reversed on the
/// basis of "absent" (fold the displayed folder and jump to an ancestor, discard the Undo
/// history, sweep tags) uses [`try_exists`] directly and falls `Err` to the exists side.
///
/// # It was originally `Path::exists()` (`CreateFileW`) (#1198 measurement)
///
/// Over SMB, opening a handle makes it real I/O, and periodic blocks of
/// **13.5s / 20.4s / 27.3s / 47.6s** were measured on a mapped network drive. Replacing it with
/// `GetFileAttributesW` (attribute query only, no handle opened) brought all samples under 1 ms.
///
/// **The only point where the meaning changes**: for a dangling symlink / junction,
/// `Path::exists()` returned `false` if it could not resolve by following the link target, but
/// `GetFileAttributesW` looks at the link itself and returns `true`. Since the item appears in
/// the listing (`FindFirstFileW`), the answer "exists" is the more correct one for a file
/// manager.
///
/// The remaining aspects that std's `Path::exists()` implicitly took care of (missed 4 times in
/// #1198) are handled by `win32_path::existing_item_wide`: beyond `MAX_PATH` it is made `\\?\`,
/// lone surrogates are handled as UTF-16, a path containing `.`/`..` is not made verbatim and is
/// left to the ordinary namespace resolution, and a trailing period/space is switched to the
/// verbatim form that points at the name itself.
pub fn exists(path: &Path) -> bool {
    try_exists(path).unwrap_or(false)
}

pub fn list_drives() -> Result<Vec<String>, AppError> {
    let mut drives = Vec::new();
    unsafe {
        let bitmask = GetLogicalDrives();
        if bitmask != 0 {
            for i in 0..26 {
                if (bitmask >> i) & 1 == 1 {
                    let drive_letter = (b'A' + i) as char;
                    drives.push(format!("{}:\\", drive_letter));
                }
            }
        }
    }
    Ok(drives)
}

/// The classification of kinds shared by the listing ([`list_directory`]) and the single-item
/// fetch ([`get_item`]) (#2402).
///
/// A file with a reparse tag whose contents can be read transparently (deduplication, WOF, Cloud
/// Files; [`is_transparent_reparse_tag`]) can be read as a real file, so it is made
/// `FileType::File`. If it were made a link type (`Symlink`), scanning and copying would fall to
/// the "it is a link, so do not follow / replicate it" side and drop the contents of the
/// deduplicated file. The `Archive` check is left before the reparse check. `tag` has meaning
/// only when the reparse attribute is set (`dwReserved0`).
fn classify_file_type(
    is_directory: bool,
    is_reparse_point: bool,
    tag: u32,
    name: &str,
) -> FileType {
    if is_directory {
        FileType::Directory
    } else if is_archive_extension(name) {
        FileType::Archive
    } else if is_reparse_point && !is_transparent_reparse_tag(tag) {
        FileType::Symlink
    } else {
        FileType::File
    }
}

pub fn get_item(path: &Path) -> Result<FileItem, AppError> {
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy())?;
        }
    }
    // An abnormal name resolves to something else in the ordinary namespace (`C:\dir\CON.` points
    // at the existing `CON`), so it is queried in a form that points at the name itself (#1706).
    // The selection is held by `existing_item_wide` (#1719).
    let path_wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        // Absence is classified as [`AppError::PathNotFound`] (#1673). However, as in
        // [`is_no_match`], the code alone cannot assert absence, and the root of an existing
        // drive also comes here (#1620). `PathNotFound` is the contract of "certainly absent"
        // across the codebase (`exists_from_lookup` / `presence_from_app_error` map only it to
        // "absent". It is the basis for irreversible actions — leaving the displayed folder,
        // sweeping tags), so do not let something undecidable claim it. If `exists()` is true,
        // it stays [`AppError::Io`] (= the undecidable "exists side").
        let handle = match FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => {
                // `PathNotFound` is read upstream as "certainly absent", so it is declared only
                // when it is definitely `Ok(false)` (= `Missing`). `Err` (undecidable) is
                // returned as the original error (#2140).
                if is_no_match(&e) && matches!(try_exists(path), Ok(false)) {
                    return Err(AppError::PathNotFound(path.display().to_string()));
                }
                return Err(to_io_error(&e));
            }
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        let _ = FindClose(handle);

        let len = find_data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(find_data.cFileName.len());
        let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

        let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_reparse_point = (find_data.dwFileAttributes
            & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
            != 0;

        let file_type =
            classify_file_type(is_directory, is_reparse_point, find_data.dwReserved0, &name);

        let size = ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
        let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
        // The creation time (#1500). Taken from the same `WIN32_FIND_DATAW` as the listing
        // without extra I/O.
        let created = filetime_to_system_time(find_data.ftCreationTime);

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            file_type,
            size,
            last_modified,
            find_data.dwFileAttributes,
        )
        .with_created(created)
        .with_reparse_tag(if is_reparse_point {
            find_data.dwReserved0
        } else {
            0
        }))
    }
}

/// The last-modified time of a folder obtained by stat-ing it **directly** (#2327).
///
/// It has been measured on local NTFS that **it can disagree with the value returned by the
/// listing (`FindFirstFileW` / `NtQueryDirectoryFile`) and [`get_item`]**: even after adding a
/// file directly under a child folder B, the modification time of B that appears when the parent
/// is enumerated **stays stale indefinitely** (it does not move even after waiting 60 seconds).
/// `get_item` (`FindFirstFileW` alone) also returns the same stale value as the listing. If B is
/// **stat-ed directly** with `GetFileAttributesExW` (the same route as .NET's
/// `Directory.GetLastWriteTimeUtc`), or if the contents of B are enumerated once, the
/// listing-side value catches up at that point. Even when it catches up, no notification is
/// issued to the parent's non-recursive watch (`ReadDirectoryChangesW`).
///
/// **Do not call it from the UI thread.** Like other Win32 metadata APIs, `GetFileAttributesExW`
/// can block for tens of seconds on an unreachable NAS (#1198; the `Path::exists()`
/// measurement). Calls are limited to background threads (`FolderSizeJob`, cache staleness
/// checks).
pub fn direct_modified(path: &Path) -> Option<std::time::SystemTime> {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard};

    let path_wide = win32_path::existing_item_wide(path);
    let mut data = windows::Win32::Storage::FileSystem::WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe {
        GetFileAttributesExW(
            PCWSTR(path_wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
        )
        .ok()?;
    }
    filetime_to_system_time(data.ftLastWriteTime)
}

/// Finds the **size on disk** of one file and the identity of its hard links (#1481).
///
/// The correct allocation value can be obtained only from **`GetFileInformationByHandleEx(
/// FileStandardInfo).AllocationSize` of a handle opened for attributes only** (measured on C:
/// NTFS 4KiB). The AllocationSize of a directory enumeration (`FindFirstFileW` etc.) lies with 0
/// for WOF compression and the like, and stays stale on one side of a hard link. Measured:
/// normal 200000B→200704, NTFS compression→16384, WOF compression→16384, sparse→0, OneDrive
/// online-only→0.
///
/// - **`FILE_FLAG_OPEN_REPARSE_POINT` is not set at first.** Setting it makes the value of a
///   WOF-compressed file unobtainable. However, a file whose reparse cannot be resolved, such as
///   an AppExecLink (`%LOCALAPPDATA%\Microsoft\WindowsApps\*.exe`, tag 0x8000001B), cannot be
///   opened (`ERROR_CANT_ACCESS_FILE`), so only when it fails with something other than the
///   "not found" family does it add `FILE_FLAG_OPEN_REPARSE_POINT` and reopen exactly once, to
///   get the allocation of the reparse point itself (measured 0).
/// - An attributes-only (`FILE_READ_ATTRIBUTES`) open does **not materialize** a cloud
///   placeholder (measured with OneDrive; no download runs).
/// - `link_id` is taken from `FileIdInfo` only when `NumberOfLinks > 1` (volume serial, 128-bit
///   FileId). It is `None` for an FS that does not return `FileIdInfo` (some NAS) or when it is
///   all zero (duplicates cannot be removed, and links are counted per name).
///
/// **Do not call it from the UI thread.** It opens a handle, so it can block for tens of seconds
/// on an unreachable NAS (#1198). Calls are limited to background threads (`FolderSizeJob`).
pub fn file_allocation(
    path: &Path,
) -> Result<crate::application::folder_size::FileAllocation, AppError> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_STANDARD_INFO, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
        OPEN_EXISTING,
    };
    use windows::core::Owned;

    let path_wide = win32_path::existing_item_wide(path);
    unsafe {
        let open = |flags| {
            CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        let handle = match open(FILE_FLAG_BACKUP_SEMANTICS) {
            Ok(h) => h,
            // The "not found" family fails as it is (reopening gives the same result).
            Err(e)
                if e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                    || e.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
            {
                return Err(to_io_error(&e));
            }
            // A file whose reparse cannot be resolved (AppExecLink etc.) has the reparse point
            // itself opened.
            Err(_) => open(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .map_err(|e| to_io_error(&e))?,
        };
        // Entrust ownership to the wrapper, so that `CloseHandle` is never forgotten on any route
        // from here on.
        let handle = Owned::new(handle);

        let mut standard = FILE_STANDARD_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileStandardInfo,
            &mut standard as *mut FILE_STANDARD_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
        .map_err(|e| to_io_error(&e))?;

        let link_id = if standard.NumberOfLinks > 1 {
            let mut id = FILE_ID_INFO::default();
            let got = GetFileInformationByHandleEx(
                *handle,
                FileIdInfo,
                &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            );
            let file_id = u128::from_le_bytes(id.FileId.Identifier);
            (got.is_ok() && file_id != 0).then_some((id.VolumeSerialNumber, file_id))
        } else {
            None
        };

        Ok(crate::application::folder_size::FileAllocation {
            allocated: standard.AllocationSize.max(0) as u64,
            link_id,
        })
    }
}

/// The identifier of the entity of `path` (the volume serial number and a 128-bit FileId).
/// `None` if it cannot be obtained or the FileId is all zero (some FS that do not return
/// `FileIdInfo`).
///
/// It queries `FileIdInfo` with an attributes-only (`FILE_READ_ATTRIBUTES`) open.
/// **`FILE_FLAG_OPEN_REPARSE_POINT` is not set** — the ID of the **entity** reached by following
/// a junction, directory symlink, or file symlink is wanted (with the link's own ID, aliases
/// would not match each other). Hard links get the same value.
///
/// **Do not call it from the UI thread.** It opens a handle, so it can block for tens of seconds
/// on an unreachable NAS (#1198).
pub fn file_identity(path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandleEx, OPEN_EXISTING,
    };
    use windows::core::Owned;

    let path_wide = win32_path::existing_item_wide(path);
    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let handle = Owned::new(handle);
        let mut id = FILE_ID_INFO::default();
        GetFileInformationByHandleEx(
            *handle,
            FileIdInfo,
            &mut id as *mut FILE_ID_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
        .ok()?;
        let file_id = u128::from_le_bytes(id.FileId.Identifier);
        (file_id != 0).then_some(crate::domain::file_system::FileIdentity {
            volume_serial: id.VolumeSerialNumber,
            file_id,
        })
    }
}

/// The rule for the names directly under `dir` (#3386).
///
/// 1. A WSL share is [`Exact`](NameEquivalence::Exact) without any I/O (its attribute cannot be
///    read, and the Linux side distinguishes case).
/// 2. Another network path is not asked: a NAS that does not answer would stall the UI thread, and a
///    share cannot report the attribute anyway (error 50 = `ERROR_NOT_SUPPORTED`).
/// 3. Otherwise the case-sensitivity attribute of the folder itself is read, and **that answer is
///    final**.
///
/// Only when the attribute is not known (2, or a folder that cannot be opened) does the listing
/// `names` decide: two names that Windows would take for one prove that the folder distinguishes
/// case ([`holds_case_variants`]). Without such a pair it is `IgnoreCaseAsWindows`: an ordinary folder
/// also keeps some names apart that share a lowercase form (#3391).
///
/// Links on the way are followed, and 1 and 2 are decided by **where they lead**: opening a
/// local-looking `C:\work\nas\dir` whose `nas` points at a NAS would wait for the NAS all the same.
pub fn directory_name_equivalence(dir: &Path, names: &[&str]) -> NameEquivalence {
    name_equivalence_of(
        dir,
        names,
        |link| std::fs::read_link(link).ok(),
        read_case_sensitive_attribute,
    )
}

/// Whether `dir` stays on the local volumes once the links among its components are followed
/// (#3394), so that opening it cannot wait on a share. `C:\work\nas\dir` with `C:\work\nas` a link
/// to `\\server\share` is not local, although its spelling is. Only the links themselves are read,
/// and following stops as soon as the location leaves the local volumes, as for
/// [`directory_name_equivalence`]. A loop of links is not local (the safe answer).
pub fn stays_on_local_volumes(dir: &Path) -> bool {
    stays_on_local_volumes_with(dir, |link| std::fs::read_link(link).ok())
}

fn stays_on_local_volumes_with(dir: &Path, read_link: impl Fn(&Path) -> Option<PathBuf>) -> bool {
    follow_local_links(dir, read_link)
        .is_some_and(|dir| !crate::infrastructure::network_path::is_network_path(&dir))
}

/// Whether `names` holds two different spellings that Windows takes for the same file name.
///
/// The decision is the OS's own ([`path_identity::same_wide`]), not Unicode lowercasing: lowercasing
/// also folds pairs that an ordinary folder keeps apart (`İ` U+0130 and `i` + U+0307), and those
/// prove nothing. Lowercasing only gathers the candidates, so a pair that it keeps apart is missed
/// (the folder then stays `IgnoreCaseAsWindows`).
///
/// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
fn holds_case_variants(names: &[&str]) -> bool {
    use std::collections::HashMap;
    let mut candidates: HashMap<String, Vec<&str>> = HashMap::new();
    for name in names {
        candidates
            .entry(name.to_lowercase())
            .or_default()
            .push(name);
    }
    let wide = |name: &str| name.encode_utf16().collect::<Vec<u16>>();
    candidates.into_values().any(|same| {
        same.iter().enumerate().any(|(i, a)| {
            same[i + 1..].iter().any(|b| {
                a != b && crate::infrastructure::path_identity::same_wide(&wide(a), &wide(b))
            })
        })
    })
}

/// Follows the links among the components of `dir` one at a time, reading only the links
/// themselves, and **stops as soon as the location leaves the local volumes** (so that nothing
/// across the network is touched). `None` when the links do not come to an end.
fn follow_local_links(dir: &Path, read_link: impl Fn(&Path) -> Option<PathBuf>) -> Option<PathBuf> {
    /// The same limit as Windows has for the reparse points in one path.
    const MAX_LINKS: usize = 63;
    let mut current = dir.to_path_buf();
    for _ in 0..=MAX_LINKS {
        if crate::infrastructure::network_path::is_network_path(&current) {
            return Some(current);
        }
        // From the root down: a component is only reached after all above it are known to be local.
        let mut above: Vec<&Path> = current.ancestors().collect();
        above.reverse();
        let next = above.into_iter().find_map(|prefix| {
            let parent = prefix.parent()?;
            let target = read_link(prefix)?;
            let rest = current.strip_prefix(prefix).ok()?;
            Some(parent.join(target).join(rest))
        });
        match next {
            Some(next) => current = next,
            None => return Some(current),
        }
    }
    None
}

/// The body of [`directory_name_equivalence`], with the attribute read replaceable so that the
/// order of the decisions can be tested without I/O (the same shape as `network_path::classify`).
fn name_equivalence_of(
    dir: &Path,
    names: &[&str],
    read_link: impl Fn(&Path) -> Option<PathBuf>,
    case_sensitive: impl Fn(&Path) -> Option<bool>,
) -> NameEquivalence {
    let known = match follow_local_links(dir, read_link) {
        Some(dir) if is_under_wsl_share(&dir) => Some(true),
        Some(dir) if crate::infrastructure::network_path::is_network_path(&dir) => None,
        Some(dir) => case_sensitive(&dir),
        None => None,
    };
    if known.unwrap_or_else(|| holds_case_variants(names)) {
        NameEquivalence::Exact
    } else {
        NameEquivalence::IgnoreCaseAsWindows
    }
}

/// Opens `dir` for its attributes (following links) and reads whether it distinguishes case.
/// `None` if it cannot be opened or the class is not supported.
fn read_case_sensitive_attribute(dir: &Path) -> Option<bool> {
    let wide = win32_path::existing_item_wide(dir);
    // SAFETY: `wide` is NUL-terminated and outlives the call, and the returned handle is owned by
    // the wrapper alone.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(|handle| Owned::new(handle))
        .ok()?
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: the buffer is `info` itself and its exact size is passed, as the class requires.
    unsafe {
        GetFileInformationByHandleEx(
            *handle,
            FileCaseSensitiveInfo,
            &mut info as *mut FILE_CASE_SENSITIVE_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
    }
    .ok()?;
    Some(info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR != 0)
}

/// Test helper: turns the case-sensitivity attribute of `dir` on or off. `false` when the
/// environment does not allow it (the caller skips its test).
#[cfg(test)]
pub(crate) fn set_case_sensitive(dir: &Path, on: bool) -> bool {
    use windows::Win32::Storage::FileSystem::{FILE_WRITE_ATTRIBUTES, SetFileInformationByHandle};
    let wide = win32_path::existing_item_wide(dir);
    // SAFETY: `wide` is NUL-terminated and outlives the call, and the returned handle is owned by
    // the wrapper alone.
    let Some(handle) = (unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(|handle| Owned::new(handle))
        .ok()
    }) else {
        return false;
    };
    let info = FILE_CASE_SENSITIVE_INFO {
        Flags: if on {
            FILE_CS_FLAG_CASE_SENSITIVE_DIR
        } else {
            0
        },
    };
    // SAFETY: the buffer is `info` itself and its exact size is passed, as the class requires.
    unsafe {
        SetFileInformationByHandle(
            *handle,
            FileCaseSensitiveInfo,
            &info as *const FILE_CASE_SENSITIVE_INFO as *const core::ffi::c_void,
            std::mem::size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
    }
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::VecSink;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::core::HRESULT;

    /// `ERROR_NOT_READY` on a removable / optical drive is "no disk", carrying the plain drive
    /// root (also for a verbatim path).
    /// Fails when: the mapping is missing, or the payload is the full path or keeps `\\?\`.
    #[test]
    fn not_ready_on_removable_or_optical_maps_to_no_media() {
        for (drive_type, path, root) in [
            (DRIVE_CDROM, r"D:\", r"D:\"),
            (DRIVE_REMOVABLE, r"E:\sub", r"E:\"),
            (DRIVE_CDROM, r"\\?\d:\dir", r"D:\"),
        ] {
            let mut asked = None;
            let e = not_ready_error(21, Path::new(path), |r| {
                asked = Some(r.to_string());
                drive_type
            });
            assert!(
                matches!(e, Some(AppError::NoMediaInDrive(ref r)) if r == root),
                "{path}: {e:?}"
            );
            assert_eq!(asked.as_deref(), Some(root), "{path}: drive type asked of");
        }
    }

    /// A disconnected NAS (remote / fixed), another error code, or a path without a drive letter
    /// stays an I/O error, and the drive type is asked only for `ERROR_NOT_READY` on a drive.
    /// Fails when: a disconnected NAS would be called "no disk", or `GetDriveTypeW` runs for
    /// every failed listing.
    #[test]
    fn not_ready_on_fixed_or_remote_stays_io() {
        assert!(not_ready_error(21, Path::new(r"C:\"), |_| 3).is_none());
        assert!(not_ready_error(21, Path::new(r"Z:\share"), |_| 4).is_none());
        let unasked = |_: &str| -> u32 { panic!("drive type must not be asked") };
        assert!(not_ready_error(5, Path::new(r"D:\"), unasked).is_none());
        assert!(not_ready_error(21, Path::new(r"\\server\share\dir"), unasked).is_none());
        assert!(not_ready_error(21, Path::new(r"relative\dir"), unasked).is_none());
    }

    /// A fixed, remote or unknown drive is ready without asking the media (#3046).
    /// Fails when: the media check runs for a NAS drive (a disconnected one blocks the UI thread
    /// for tens of seconds) or for a fixed disk.
    #[test]
    fn drive_ready_does_not_probe_fixed_or_remote_drives() {
        for drive_type in [0, 1, 3, 4, 6] {
            assert!(
                drive_ready_with(
                    r"C:\",
                    |_| drive_type,
                    |_| panic!("media must not be asked")
                ),
                "drive type {drive_type}"
            );
        }
    }

    /// A removable or optical drive follows the media check, asked of the same root (#3046).
    /// Fails when: an empty DVD / card reader is reported ready (the cycle stops on it again), or
    /// a drive with media is reported not ready.
    #[test]
    fn drive_ready_follows_the_media_check_on_removable_or_optical() {
        for drive_type in [DRIVE_REMOVABLE, DRIVE_CDROM] {
            for present in [true, false] {
                let mut asked = None;
                let ready = drive_ready_with(
                    r"D:\",
                    |_| drive_type,
                    |r| {
                        asked = Some(r.to_string());
                        present
                    },
                );
                assert_eq!(ready, present, "type {drive_type}, media {present}");
                assert_eq!(asked.as_deref(), Some(r"D:\"));
            }
        }
    }

    /// Hard links are the same entity and so get the same identifier; a different file gets a
    /// different identifier.
    /// Fails when: the ID of the handle is not taken and the path or size is substituted / only
    /// one of the volume and the FileId is looked at.
    #[test]
    fn file_identity_matches_for_hard_links_and_differs_otherwise() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let a = temp.path().join("a.bin");
        let b = temp.path().join("b.bin");
        let other = temp.path().join("other.bin");
        std::fs::write(&a, b"same").expect("a");
        std::fs::write(&other, b"same").expect("other");
        std::fs::hard_link(&a, &b).expect("hard link");
        let ia = file_identity(&a).expect("identifier of a");
        let ib = file_identity(&b).expect("identifier of b");
        let io = file_identity(&other).expect("identifier of other");
        assert_eq!(ia, ib);
        assert_ne!(
            ia, io,
            "a different file gets a different identifier even with the same contents"
        );
        assert!(file_identity(&temp.path().join("missing.bin")).is_none());
    }

    /// The identifier of the entity is the same through a directory symlink too. Skipped in an
    /// environment that cannot create symbolic links (neither developer mode nor elevation).
    /// Fails when: `FILE_FLAG_OPEN_REPARSE_POINT` is set and the link itself is opened.
    #[test]
    fn file_identity_is_equal_through_a_directory_link() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let real = temp.path().join("real");
        std::fs::create_dir(&real).expect("real");
        std::fs::write(real.join("x.bin"), b"x").expect("x");
        let link = temp.path().join("link");
        if std::os::windows::fs::symlink_dir(&real, &link).is_err() {
            eprintln!("skipped because the environment cannot create symlinks");
            return;
        }
        let direct = file_identity(&real.join("x.bin")).expect("direct");
        let via = file_identity(&link.join("x.bin")).expect("via the link");
        assert_eq!(direct, via);
        assert_eq!(file_identity(&real), file_identity(&link));
    }

    /// The allocated size rounds up to the cluster. A 1-byte file is within 1 cluster, and 200000
    /// bytes is at least the logical size and a cluster multiple (a multiple of 4096; the NTFS
    /// default. This assumes C: on dev/CI).
    #[test]
    fn file_allocation_reports_cluster_rounded_size() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let small = temp.path().join("small.bin");
        let big = temp.path().join("big.bin");
        std::fs::write(&small, [1u8]).expect("write");
        std::fs::write(&big, vec![7u8; 200_000]).expect("write");

        let s = file_allocation(&small).expect("small");
        assert!(s.allocated <= 65536, "actual: {}", s.allocated);
        assert_eq!(s.link_id, None);

        let b = file_allocation(&big).expect("big");
        assert!(b.allocated >= 200_000, "actual: {}", b.allocated);
        assert_eq!(
            b.allocated % 4096,
            0,
            "should be a cluster multiple: {}",
            b.allocated
        );
        assert_eq!(b.link_id, None);
    }

    /// Two names of a hard link return the same link_id (the basis for counting the allocation
    /// only once).
    #[test]
    fn file_allocation_shares_link_id_between_hardlinks() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let a = temp.path().join("a.bin");
        let b = temp.path().join("b.bin");
        std::fs::write(&a, vec![7u8; 5000]).expect("write");
        std::fs::hard_link(&a, &b).expect("hard link");

        let fa = file_allocation(&a).expect("a");
        let fb = file_allocation(&b).expect("b");
        assert!(
            fa.link_id.is_some(),
            "should be Some when the link count is 2"
        );
        assert_eq!(fa.link_id, fb.link_id);
    }

    /// A reparse file that could not be opened (AppExecLink etc.) also becomes `Ok` on a reopen.
    /// In an environment where WindowsApps has no file with the reparse attribute (0x400), it
    /// returns without verifying anything.
    #[test]
    fn file_allocation_opens_unresolvable_reparse_files() {
        use std::os::windows::fs::MetadataExt;

        let Ok(local) = std::env::var("LOCALAPPDATA") else {
            eprintln!("skip: LOCALAPPDATA is missing");
            return;
        };
        let dir = Path::new(&local).join("Microsoft").join("WindowsApps");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            eprintln!("skip: WindowsApps cannot be read");
            return;
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_file() && meta.file_attributes() & 0x400 != 0 {
                let path = entry.path();
                assert!(
                    file_allocation(&path).is_ok(),
                    "should be openable: {}",
                    path.display()
                );
                checked += 1;
            }
        }
        if checked == 0 {
            eprintln!("skip: no file with the reparse attribute in WindowsApps");
        }
    }

    /// A missing path is `Err` (the caller substitutes the logical size).
    #[test]
    fn file_allocation_missing_path_is_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        assert!(file_allocation(&temp.path().join("none.bin")).is_err());
    }

    /// Builds an error from a `u32` HRESULT. Written in the same look as the value that actually
    /// arrives (`0x80070003`).
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    /// Both the listing and the single fetch carry the creation time (#1500), and the value
    /// matches the answer of **an API other than `FindFirstFileW`**
    /// (`std::fs::Metadata::created` = the `GetFileInformationByHandle` family).
    ///
    /// Looking only at "it is `Some`" would let a mix-up that reads `ftLastWriteTime` pass green,
    /// so it is matched against the value from an independent route. The point is **rewriting the
    /// modification time to 10 years ago to separate the two**; if it is only created and
    /// written, the creation time and the modification time are the same 100ns value, and they
    /// would match even if mixed up.
    #[test]
    fn listing_and_get_item_supply_the_creation_time_from_find_data() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let file = temp.path().join("created.txt");
        std::fs::write(&file, b"x").expect("write");

        let long_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 365 * 24 * 60 * 60);
        crate::infrastructure::local_filesystem::crud::update_timestamps(
            &file,
            None,
            Some(long_ago),
            None,
            None,
        )
        .expect("rewriting the modification time");

        let truth = std::fs::metadata(&file)
            .expect("metadata")
            .created()
            .expect("NTFS has a creation time");

        let mut sink = VecSink::default();
        list_directory(temp.path(), &mut sink, None).expect("list");
        let listed = sink
            .items
            .iter()
            .find(|i| i.name == "created.txt")
            .expect("the target is in the listing result");
        assert_eq!(
            listed.created,
            Some(truth),
            "the creation time of the listing differs from the answer of the other API"
        );
        assert_ne!(
            listed.created, listed.last_modified,
            "the creation time is a copy of the modification time"
        );

        let single = get_item(&file).expect("get_item");
        assert_eq!(
            single.created,
            Some(truth),
            "the creation time of the single fetch differs from the answer of the other API"
        );

        // `..` is a synthesized item, so it has no timestamps.
        let parent = sink
            .items
            .iter()
            .find(|i| i.name == "..")
            .expect("`..` is present");
        assert_eq!(parent.created, None);
    }

    /// "No match" arrives **in the HRESULT-wrapped form**.
    #[test]
    fn is_no_match_accepts_hresult_wrapped_codes() {
        assert!(is_no_match(&error_from(0x80070002))); // ERROR_FILE_NOT_FOUND
        assert!(is_no_match(&error_from(0x80070003))); // ERROR_PATH_NOT_FOUND
    }

    /// **A bare Win32 code does not arrive.** Comparing with `2` / `3` was the hole of #1673, and
    /// unless this direction is measured, a mutation reverting to the original way passes green.
    #[test]
    fn is_no_match_rejects_bare_win32_codes_and_other_failures() {
        assert!(!is_no_match(&error_from(ERROR_FILE_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(ERROR_PATH_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(0x80070005))); // ERROR_ACCESS_DENIED
        assert!(!is_no_match(&error_from(0x80004005))); // E_FAIL
    }

    /// A failure outside the classification builds the [`std::io::Error`] from the Win32 code
    /// (#1673: with the HRESULT as it was, the user saw `os error -2147024891`). Since windows-rs
    /// 0.101 a plain `into()` gives the same result, so this no longer tells the two apart; the
    /// crate conversion itself is pinned by
    /// `win32_error_codes::tests::windows_error_converts_to_the_win32_io_error`.
    #[test]
    fn to_io_error_uses_the_win32_code_not_the_raw_hresult() {
        let AppError::Io(io) = to_io_error(&error_from(0x80070005)) else {
            panic!("expected Io");
        };
        assert_eq!(io.raw_os_error(), Some(ERROR_ACCESS_DENIED.0 as i32));
    }

    /// Even with "no match", if the path really exists it finishes normally as an **empty
    /// directory** and hands over the accumulated `..`. The route where `ERROR_FILE_NOT_FOUND`
    /// is returned although the path exists (an empty drive root) cannot be produced from a unit
    /// test, so only the classification of the failure is pinned here.
    #[test]
    fn a_no_match_failure_on_an_existing_path_finishes_as_an_empty_directory() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut sink = VecSink::default();
        let batch = vec![FileItem::new(
            "..".to_string(),
            temp.path().to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )];

        let res = finish_failed_listing(&error_from(0x80070003), temp.path(), batch, &mut sink);

        assert!(
            res.is_ok(),
            "an empty directory must not be a failure: {res:?}"
        );
        assert_eq!(
            sink.items.len(),
            1,
            "the accumulated `..` must be handed over"
        );
    }

    /// With the same code, if the path does not really exist it is
    /// [`AppError::PathNotFound`].
    #[test]
    fn a_no_match_failure_on_a_missing_path_is_path_not_found() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070003), &missing, Vec::new(), &mut sink);

        assert!(
            matches!(res, Err(AppError::PathNotFound(_))),
            "expected PathNotFound, got {res:?}"
        );
        assert!(sink.items.is_empty(), "a failed listing hands over nothing");
    }

    /// A failure outside the classification stays [`AppError::Io`] even if the path does not
    /// exist. If access denied were read as "absent", the upper layer would decide it may leave
    /// the displayed folder.
    #[test]
    fn other_failures_stay_io_even_when_the_path_is_missing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070005), &missing, Vec::new(), &mut sink);

        assert!(matches!(res, Err(AppError::Io(_))), "got {res:?}");
    }

    /// If the existence check right after "no match" turns undecidable (`Err`), it is **not
    /// completed** as an empty directory (#2140). It fails under a mutation that lumps everything
    /// other than `Ok(false)` into an empty directory (a momentary drop would become the silent
    /// result "an empty folder with only `..` opened normally").
    #[test]
    fn a_no_match_failure_with_unknown_presence_is_not_an_empty_listing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut sink = VecSink::default();
        let batch = vec![FileItem::new(
            "..".to_string(),
            temp.path().to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )];
        let unknown = Err(AppError::Io(std::io::Error::from_raw_os_error(59)));

        let res = finish_no_match_listing(
            &error_from(0x80070003),
            temp.path(),
            unknown,
            batch,
            &mut sink,
        );

        assert!(
            matches!(res, Err(AppError::Io(_))),
            "undecidable is returned as the listing's own error (neither PathNotFound nor Ok): {res:?}"
        );
        assert!(
            sink.items.is_empty(),
            "a failed listing does not hand over `..` either"
        );
    }

    #[test]
    fn presence_from_error_reports_missing_only_when_certain() {
        use windows::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND,
        };
        // Only codes that can assert "nothing of that name exists" are Missing = may fold to an
        // ancestor.
        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_INVALID_NAME.0,
            ERROR_INVALID_DRIVE.0,
        ] {
            assert_eq!(presence_from_error(code), PathPresence::Missing, "{code}");
        }
    }

    #[test]
    fn presence_from_error_keeps_transient_network_failures_unknown() {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BAD_NETPATH, ERROR_NETNAME_DELETED, ERROR_SEM_TIMEOUT,
        };
        // One must not be thrown out of the displayed folder merely because the network dropped
        // for a moment, the other end is down, or there is no permission. On a real mapped
        // network drive there was a moment when `Path::exists()` waited 39.7 seconds and then
        // answered "absent" (#1198).
        for code in [
            ERROR_BAD_NETPATH.0,
            ERROR_NETNAME_DELETED.0,
            ERROR_SEM_TIMEOUT.0,
            ERROR_ACCESS_DENIED.0,
        ] {
            assert_eq!(presence_from_error(code), PathPresence::Unknown, "{code}");
            assert!(!presence_from_error(code).is_missing());
        }
    }

    /// An existing path with a `.` in the middle must not be misjudged as "gone" (PR#1204 review
    /// finding).
    ///
    /// A verbatim path does not resolve `.`, so if `C:\foo\.\bar` were made `\\?\` as it is, it
    /// would become `Missing` although it exists. `Path::components()` normalizes away a `.` in
    /// the middle, so a guard there would slip through — **the same picture is pinned on a real
    /// file system**.
    #[test]
    fn path_presence_handles_dot_segments_in_real_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let inner = tmp.path().join("foo").join("bar");
        std::fs::create_dir_all(&inner).expect("create_dir_all");

        let dotted = tmp.path().join("foo").join(".").join("bar");
        assert_eq!(path_presence(&dotted), PathPresence::Present);

        let dotdot = tmp.path().join("foo").join("bar").join("..").join("bar");
        assert_eq!(path_presence(&dotdot), PathPresence::Present);

        // A nonexistent one stays Missing even with a `.` in between (the guard did not make it
        // lax).
        let gone = tmp.path().join("foo").join(".").join("no-such-child");
        assert_eq!(path_presence(&gone), PathPresence::Missing);
    }

    /// A path containing a trailing period / space answers about **the item of that name**
    /// (#1719).
    ///
    /// # The answer has changed since PR#1204
    ///
    /// This originally pinned "gives the same answer as the pre-replacement `Path::exists()` (=
    /// the ordinary namespace)". The ordinary namespace resolves `foo.\bar` to `foo\bar`, so the
    /// contract was that returning `Present` is correct even if only `foo` exists.
    ///
    /// #1706 / #1719 removed that premise. Both the listing and the query now point at "the item
    /// of that name", so `foo.\bar` **cannot be opened** (`PathNotFound`). Matching only this to
    /// the ordinary namespace would **answer "alive" for a folder that cannot be opened**, and
    /// when the neighbor disappeared / appeared it would judge the life or death of the displayed
    /// folder by the neighbor. So the reference is aligned to the [`exists`] side.
    ///
    /// What #1198 guards is the path containing `.` / `..`
    /// (`path_presence_handles_dot_segments_in_real_paths`), which still keeps the ordinary
    /// namespace resolution.
    #[test]
    fn path_presence_answers_about_the_named_item_for_trailing_dot_and_space() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("foo").join("bar")).expect("create_dir_all");

        // There is no item named `foo.` (what exists is `foo`), so Missing.
        let via_dot = tmp.path().join("foo.").join("bar");
        assert_eq!(path_presence(&via_dot), PathPresence::Missing);
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar.")),
            PathPresence::Missing
        );
        assert_eq!(
            path_presence(&tmp.path().join("foo").join("bar ")),
            PathPresence::Missing
        );

        // An abnormal name that exists is Present (so the implementation is not one that passes
        // with "always Missing").
        let real_dot = tmp.path().join("dotdir.");
        std::fs::create_dir(win32_path::exact_path(&real_dot)).expect("create dotdir.");
        assert_eq!(path_presence(&real_dot), PathPresence::Present);

        // The decision criterion matches the listing / query side (`exists`). If this diverges,
        // it becomes either "told it is gone although it can be opened" or "told it is alive
        // although it cannot be opened".
        for p in [
            via_dot,
            tmp.path().join("foo").join("bar."),
            tmp.path().join("foo").join("bar "),
            // A trailing space on an intermediate segment is not resolved even in the ordinary
            // namespace (= both say "absent").
            tmp.path().join("foo ").join("bar"),
            real_dot,
            tmp.path().join("foo").join("bar"),
        ] {
            assert_eq!(
                path_presence(&p) != PathPresence::Missing,
                exists(&p),
                "{p:?} should give the same answer as exists()"
            );
        }
    }

    /// That [`exists_from_probe`] folds only "certainly absent" (`Missing`) into `Ok(false)`
    /// (#2140).
    ///
    /// This test fails under both **a mutation that folds Unknown into `Ok(false)`** (the very
    /// defect of the Issue — a momentary NAS drop turns into "path not found") and **a mutation
    /// that makes Missing an `Err`** (even an ordinary absence check is treated as an error).
    #[test]
    fn try_exists_folds_only_confirmed_absence_to_false() {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND,
            ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_NETNAME_DELETED, ERROR_PATH_NOT_FOUND,
            ERROR_SEM_TIMEOUT,
        };

        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_INVALID_NAME.0,
            ERROR_INVALID_DRIVE.0,
        ] {
            assert!(
                matches!(exists_from_probe(Err(code)), Ok(false)),
                "certain absence {code} is Ok(false): {:?}",
                exists_from_probe(Err(code))
            );
        }

        for code in [
            ERROR_BAD_NETPATH.0,
            ERROR_NETNAME_DELETED.0,
            ERROR_BAD_NET_NAME.0,
            ERROR_SEM_TIMEOUT.0,
            ERROR_ACCESS_DENIED.0,
        ] {
            match exists_from_probe(Err(code)) {
                Err(AppError::Io(e)) => {
                    assert_eq!(e.raw_os_error(), Some(code as i32), "code={code}");
                }
                other => panic!("code={code} expected Err(AppError::Io): {other:?}"),
            }
        }

        assert!(matches!(
            exists_from_probe(Ok(FILE_ATTRIBUTE_DIRECTORY.0)),
            Ok(true)
        ));
    }

    /// A live verification of how `GetFileAttributesW` to an unreachable UNC share is classified
    /// on a real machine (#2140). Not a CI target; for real-machine verification:
    /// `cargo test --lib try_exists_unreachable_share_probe -- --ignored --nocapture`.
    ///
    /// Depending on the state of the SMB client (DNS resolution failure, a connection failure
    /// after name resolution, etc.) it becomes one of 53 / 67 / 1231, so the value is not pinned.
    /// Only **that it is `Err(AppError::Io)`** (= that it is not folded into `Ok(false)`) is
    /// pinned.
    #[test]
    #[ignore]
    fn try_exists_unreachable_share_probe() {
        let path = Path::new(r"\\127.0.0.1\nosuchshare\x.txt");

        let result = try_exists(path);
        println!(
            "try_exists({path:?}) = {result:?}, raw_os_error = {:?}",
            match &result {
                Err(AppError::Io(e)) => e.raw_os_error(),
                _ => None,
            }
        );
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "an unreachable share should be an undecidable Err: {result:?}"
        );

        assert!(!exists(path), "exists() folds Err into false");
        assert_eq!(
            path_presence(path),
            PathPresence::Unknown,
            "path_presence should also fall to the exists side (Unknown)"
        );
    }

    /// Fails when: the attribute is read from the wrong folder (the parent or a sibling instead of
    /// the folder itself), an inherited look is assumed for a child, or a folder that is not
    /// marked becomes `Exact`.
    #[test]
    fn directory_name_equivalence_reads_the_attribute_of_the_folder_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let marked = tmp.path().join("marked");
        let plain = tmp.path().join("plain");
        std::fs::create_dir(&marked).unwrap();
        std::fs::create_dir(&plain).unwrap();
        if !set_case_sensitive(&marked, true) {
            eprintln!("skipped: cannot set the case-sensitivity attribute here");
            return;
        }
        let child = marked.join("child");
        std::fs::create_dir(&child).unwrap();
        if !set_case_sensitive(&child, false) {
            eprintln!("skipped: cannot clear the case-sensitivity attribute here");
            return;
        }
        assert_eq!(
            directory_name_equivalence(&marked, &[]),
            NameEquivalence::Exact
        );
        assert_eq!(
            directory_name_equivalence(&plain, &[]),
            NameEquivalence::IgnoreCaseAsWindows
        );
        assert_eq!(
            directory_name_equivalence(&child, &[]),
            NameEquivalence::IgnoreCaseAsWindows
        );
    }

    /// Fails when: a WSL share is decided by reading an attribute (the closure would panic) or is
    /// not `Exact`.
    #[test]
    fn directory_name_equivalence_treats_a_wsl_share_as_exact_without_io() {
        for p in [r"\\wsl.localhost\Ubuntu", r"\\wsl$\Ubuntu\home\a"] {
            let got = name_equivalence_of(
                Path::new(p),
                &[],
                |_| panic!("must not look for links in {p}"),
                |_| panic!("must not read {p}"),
            );
            assert_eq!(got, NameEquivalence::Exact, "{p}");
        }
    }

    /// Fails when: a network path is asked for its attribute (a NAS that does not answer would
    /// stall the UI thread) or is not `IgnoreCaseAsWindows`.
    #[test]
    fn directory_name_equivalence_does_not_query_a_network_path() {
        let got = name_equivalence_of(
            Path::new(r"\\server\share\dir"),
            &[],
            |_| panic!("must not look for links in a network path"),
            |_| panic!("must not query a network path"),
        );
        assert_eq!(got, NameEquivalence::IgnoreCaseAsWindows);
    }

    /// Fails when: a local-looking path is decided by its spelling alone, so a link on the way to
    /// a NAS is opened and the UI thread waits for the NAS, or anything below that link is touched.
    #[test]
    fn directory_name_equivalence_decides_by_where_a_link_leads() {
        for (target, expected) in [
            (r"\\nas\share", NameEquivalence::IgnoreCaseAsWindows),
            (r"\\?\UNC\nas\share", NameEquivalence::IgnoreCaseAsWindows),
            (r"\\wsl.localhost\Ubuntu", NameEquivalence::Exact),
            (r"\\?\UNC\wsl.localhost\Ubuntu", NameEquivalence::Exact),
        ] {
            let got = name_equivalence_of(
                Path::new(r"C:\work\link\dir"),
                &[],
                |p| {
                    assert_ne!(p, Path::new(r"C:\work\link\dir"), "below the link");
                    // `hop` is reached through a relative link, so two links are followed.
                    if p == Path::new(r"C:\work\link") {
                        Some(PathBuf::from("hop"))
                    } else if p == Path::new(r"C:\work\hop") {
                        Some(PathBuf::from(target))
                    } else {
                        None
                    }
                },
                |p| panic!("must not open {p:?}"),
            );
            assert_eq!(got, expected, "{target}");
        }
        // A loop comes to an end without opening anything.
        let looped = name_equivalence_of(
            Path::new(r"C:\a"),
            &[],
            |p| (p == Path::new(r"C:\a")).then(|| PathBuf::from("a")),
            |p| panic!("must not open {p:?}"),
        );
        assert_eq!(looped, NameEquivalence::IgnoreCaseAsWindows);
    }

    /// A local spelling that a link leads to a share is not local (#3394, PR review).
    ///
    /// Fails when: only the spelling is tested (a link to a share passes as local and the identity
    /// lookup opens the share on the UI thread), or a loop of links passes as local.
    #[test]
    fn stays_on_local_volumes_follows_links() {
        let via = |target: &'static str| {
            move |p: &Path| (p == Path::new(r"C:\work\nas")).then(|| PathBuf::from(target))
        };
        let dir = Path::new(r"C:\work\nas\dir");
        assert!(!stays_on_local_volumes_with(dir, via(r"\\server\share")));
        assert!(!stays_on_local_volumes_with(
            dir,
            via(r"\\?\UNC\server\share")
        ));
        assert!(stays_on_local_volumes_with(dir, via(r"C:\data")));
        assert!(stays_on_local_volumes_with(dir, |_| None));
        assert!(!stays_on_local_volumes_with(
            Path::new(r"\\server\share\dir"),
            |_| None
        ));
        assert!(!stays_on_local_volumes_with(
            Path::new(r"C:\a"),
            |p: &Path| (p == Path::new(r"C:\a")).then(|| PathBuf::from("a"))
        ));
    }

    /// Fails when: the listing overrules an attribute that was read, is not looked at where the
    /// attribute is unknown (a network path, a folder that cannot be opened), or a pair that
    /// Windows keeps apart in an ordinary folder counts as evidence.
    #[test]
    fn directory_name_equivalence_uses_the_listing_only_without_an_attribute() {
        use NameEquivalence::{Exact, IgnoreCaseAsWindows};
        const VARIANTS: &[&str] = &["x.txt", "Ä.txt", "ä.txt"];
        // The same under Unicode lowercasing, different files in an ordinary NTFS folder.
        const APART: &[&str] = &["\u{130}.txt", "i\u{307}.txt", "\u{212A}.txt", "k.txt"];
        let local = Path::new(r"C:\work");
        let share = Path::new(r"\\server\share");
        for (dir, attribute, names, expected) in [
            (local, Some(false), VARIANTS, IgnoreCaseAsWindows),
            (local, Some(true), &["a.txt"][..], Exact),
            (local, None, VARIANTS, Exact),
            (share, None, VARIANTS, Exact),
            (share, None, APART, IgnoreCaseAsWindows),
            (
                share,
                None,
                &["a.txt", "a.txt", "b.txt"][..],
                IgnoreCaseAsWindows,
            ),
        ] {
            let got = name_equivalence_of(dir, names, |_| None, |_| attribute);
            assert_eq!(got, expected, "{dir:?} {attribute:?} {names:?}");
        }
    }

    /// The premise of the test above, on a real ordinary folder: the names coexist there.
    #[test]
    fn an_ordinary_folder_keeps_names_apart_that_lowercasing_folds() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["\u{130}.txt", "i\u{307}.txt", "\u{212A}.txt", "k.txt"] {
            std::fs::write(tmp.path().join(name), b"").unwrap();
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 4);
    }

    /// Fails when: following the links loses a case-sensitive folder behind a local junction.
    #[test]
    fn directory_name_equivalence_reads_through_a_local_junction() {
        let tmp = tempfile::tempdir().unwrap();
        let marked = tmp.path().join("marked");
        std::fs::create_dir(&marked).unwrap();
        if !set_case_sensitive(&marked, true) {
            eprintln!("skipped: cannot set the case-sensitivity attribute here");
            return;
        }
        std::fs::create_dir(marked.join("child")).unwrap();
        let junction = tmp.path().join("junction");
        crate::tests::links::make_junction(&junction, &marked);
        assert_eq!(
            directory_name_equivalence(&junction, &[]),
            NameEquivalence::Exact
        );
        assert_eq!(
            directory_name_equivalence(&junction.join("child"), &[]),
            NameEquivalence::Exact,
            "a new child takes over the attribute"
        );
    }
}
