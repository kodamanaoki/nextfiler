use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{DeleteOutcome, RenameBatchOutcome, RenameIntent};
use crate::infrastructure::filetime_utils::system_time_to_filetime;
use crate::infrastructure::local_filesystem::display_names;
use crate::infrastructure::local_filesystem::ntfs_attributes;
use crate::infrastructure::local_filesystem::progress_sink::ProgressSink;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use crate::infrastructure::local_filesystem::write_denied;
use crate::infrastructure::process_launch::to_wide;
use crate::infrastructure::restart_manager;
use crate::infrastructure::win32_path;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION,
    FOF_SILENT, FOF_WANTNUKEWARNING, FileOperation, IFileOperation, IFileOperationProgressSink,
    IShellItem, SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

/// Before the path goes to the conversion that points at "that very item", aligns it to an
/// **absolute path resolved against the cwd** (#1727).
///
/// The list puts a relative path that has no prefix (drive letter / UNC) **as it is** into
/// `FileItem.path` (see `query::list_directory`; `.` / `..` mean "relative to the process's current
/// directory", so they are not normalized). If that relative path went through
/// `normalize_path_buf` here, **a leading `..` would silently vanish through `pop()` on an empty
/// buffer**, and `..\name` would turn into `name` directly under the cwd — touching a different
/// item when the intent was to change the parent's item (review finding P2 of PR#1738).
///
/// Skipping the normalization instead would hand a path containing `.` / `..` straight to
/// `exact_wide` (the OS does not resolve them in verbatim form). **Anchoring to the cwd first and
/// then normalizing** satisfies both, and the rescue for abnormal names (verbatim conversion) works
/// for relative paths too. Only when anchoring is impossible (the cwd cannot be obtained) is the
/// input returned as it is, so that its meaning does not change.
///
/// A path with a prefix has nothing to do with the cwd, so it is only normalized. A drive-relative
/// path (`X:name`) is also aligned to `X:\name` here (#958. `Path::join` is replaced by a
/// counterpart that has a prefix, so the result is the same even if it went to the anchor side).
pub(super) fn resolved_target(path: &Path) -> PathBuf {
    use std::path::Component;
    if matches!(path.components().next(), Some(Component::Prefix(_))) {
        return crate::domain::virtual_path::normalize_path_buf(path);
    }
    match std::env::current_dir() {
        Ok(cwd) => crate::domain::virtual_path::normalize_path_buf(&cwd.join(path)),
        Err(_) => path.to_path_buf(),
    }
}

/// After going through [`resolved_target`], turns the path into the form handed to `std::fs`
/// (`existing_item_path`).
///
/// The two steps are folded into one entry point — passing only through [`resolved_target`] to
/// `std::fs` normalizes the path but **misses the choice of conversion**, and an abnormal name
/// stays in the normal namespace and points at its neighbor (this omission actually made
/// `open_write` truncate the neighbor).
pub(super) fn resolved_item_path(path: &Path) -> PathBuf {
    win32_path::existing_item_path(&resolved_target(path))
}

/// Rewrites the attributes of the given path.
///
/// The target is an **existing item the app holds from the list**, so it goes through
/// `existing_item_wide` (#1727). With the default conversion, `C:\dir\dot.` resolves to
/// `C:\dir\dot` in the normal namespace, and if an ordinary `dot` sits next to it,
/// `SetFileAttributesW` **succeeds and rewrites the neighbor's attributes** — `Ok(())` comes back
/// and the intended side does not change (measurement). It is the same kind of accident as deletion
/// and rename (#1706), but since nothing disappears, **there is no way to notice that something
/// changed**.
///
/// `exact_wide` does not resolve `.` / `..`, so the path goes through [`resolved_target`] before
/// the choice of conversion (the same order as [`update_timestamps`] / [`read_timestamps`]).
///
/// Compressed `C` / encrypted `E` do not change through `SetFileAttributesW` (it returns success
/// and ignores them), so the current attributes are read and delegated to
/// [`ntfs_attributes::apply`], which changes them with FSCTL / EFS (#1464). `NOT_CONTENT_INDEXED`
/// is reflected as an ordinary attribute. An unsupported environment yields
/// `AppError::Unsupported`.
///
/// It is a kernel32 file API, so `\\?\` is attached (so that it does not fail beyond `MAX_PATH`;
/// #1327). Even within the same file, the side that passes the path to
/// `SHCreateItemFromParsingName` does not convert — the shell does not accept `\\?\` (see
/// `infrastructure::win32_path`).
pub fn set_attributes(path: &Path, attributes: u32) -> Result<(), AppError> {
    set_attributes_masked(path, attributes, u32::MAX)
}

/// The mask version of [`set_attributes`]. Only the bits of `mask` take the value of `attributes`;
/// the rest keep **the actual attributes at the time of the call**
/// (`(cur & !mask) | (attributes & mask)`). This is so that even when the values in the list or
/// the Undo record are stale, the C / E that the operation did not touch are not dragged in
/// (#1464).
pub fn set_attributes_masked(path: &Path, attributes: u32, mask: u32) -> Result<(), AppError> {
    let path = resolved_target(path);
    let path_wide = win32_path::existing_item_wide(&path);

    let current = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if current == INVALID_FILE_ATTRIBUTES {
        return Err(AppError::Io(std::io::Error::last_os_error()));
    }
    let new = (current & !mask) | (attributes & mask);
    ntfs_attributes::apply(&path_wide, current, new)
}

/// Deletes the `Zone.Identifier` (Mark of the Web) stream of `path` (#1373).
///
/// Like [`set_attributes`], it goes through [`resolved_target`] and then delegates to
/// [`crate::infrastructure::zone_identifier::remove`] — the assembly of the stream path itself is
/// concentrated in the single `stream_wide` over there.
pub fn remove_zone_identifier(path: &Path) -> Result<bool, AppError> {
    let path = resolved_target(path);
    crate::infrastructure::zone_identifier::remove(&path)
}

/// Writes the `Zone.Identifier` (Mark of the Web) stream of `path` with `zone` (#3213).
///
/// Like [`remove_zone_identifier`], it goes through [`resolved_target`] and delegates to
/// [`crate::infrastructure::zone_identifier::write`].
pub fn write_zone_identifier(
    path: &Path,
    zone: crate::domain::zone_identifier::ZoneId,
) -> Result<(), AppError> {
    let path = resolved_target(path);
    crate::infrastructure::zone_identifier::write(&path, zone)
}

/// Creates a directory and returns **the path actually created**.
///
/// The return value is the normalized path, not the input. If the caller redid the normalization,
/// changing this function's normalization would silently make the creation target and the return
/// value disagree, so there is a single source (#958).
///
/// # Why only this one does not use the shell (#1705)
///
/// The other write operations (rename, delete, copy / move) go through `IFileOperation`, but
/// **creation alone uses `std::fs`**. `IFileOperation::NewItem` fails for a parent beyond
/// `MAX_PATH` (260), which happens in a process that is not long-path aware — that is, on a
/// machine where the OS registry value
/// `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled` is at its default of 0.
/// Measurement (the probe of #1705, 2026-08-16; with a control that removed the declaration and
/// confirmed that `RtlAreLongPathsEnabled()` is `false`):
///
/// | Call | Process that is not long-path aware | Control (short path) |
/// | --- | --- | --- |
/// | `RenameItem` / `CopyItem` / `DeleteItem` | actually works even beyond 260 | — |
/// | `NewItem` | **is not created** | is created |
///
/// What makes this defect nasty is that **the way it fails changes with the flags**, and neither
/// way can be fixed:
///
/// - With `FOF_NOERRORUI` set: `PerformOperations()` returns **`Ok`**. The failure shows up only in
///   `GetAnyOperationsAborted()`, so **it returns a "path that was not created" with `Ok`**.
/// - With the flags this function actually used (`FOF_ALLOWUNDO | FOF_NOCONFIRMATION`): the shell's
///   "the destination path is too long" modal appears and **the calling thread stops there**. The
///   user can do nothing about this dialog coming from a worker thread, and depending on how it is
///   closed, the result is `Ok` or an error (`0x80270000` for `WM_CLOSE`).
///
/// The former is recorded in the history (`OperationRecord::Create`) as a success, and in a
/// cross-file-system copy (the destination digging of `job_manager`) it becomes a mismatch where
/// **the `create_dir_all` below creates only the parent and the leaf is missing**.
///
/// What the replacement loses is only **the shell's own Undo stack** (`FOF_ALLOWUNDO`). The app's
/// Undo is its own history of `OperationRecord::Create`, so it is not affected. The
/// intermediate directories were already created by the `create_dir_all` below = `std::fs`, so the
/// mismatch of "only the leaf goes through the shell" also disappears here. [`create_file`], which
/// creates an empty file, is also `std::fs`, so the creation operations line up in one system.
/// Normal creation does not require COM (the old implementation went through `CoCreateInstance`,
/// so calling it from a thread that had not initialized COM gave `CO_E_NOTINITIALIZED`). Only the
/// recreation of #2344 below uses COM, and if COM is not initialized it does not recreate and
/// returns the original access-denied error.
///
/// # A collision with an existing name becomes an "error" (a change from the old implementation; #1705)
///
/// When the same name existed, `NewItem` **silently created `dup (2)` and returned `Ok`**
/// (measurement). This function has a contract (#958) to return the input path (`dup`), so **the
/// return value and what was actually created disagreed** — `OperationRecord::Create.created`
/// pointed at the existing `dup`, and its Undo would **send the user's existing folder to the
/// Recycle Bin**. The name is what the user states explicitly in the input dialog, so reporting it
/// with [`AppError::AlreadyExists`] (`Recoverable` = error toast) is more correct than numbering it
/// on our own. The automatic numbering of a unique name is needed by `CreateFileJob`, which is
/// given only a base name, and there the job does it.
///
/// # Recreate with the shell only on access denied (#2344)
///
/// In a place that needs administrator rights (`C:\Program Files` etc.), `std::fs` stops with
/// access denied and cannot elevate. So **only on access denied**, if the conditions
/// ([`should_elevate_create`]) are met, it recreates with `NewItem` and makes the shell elevate
/// ([`elevate_create_or`]). To avoid the long-path defect above, a path of `MAX_PATH` or more is
/// not sent down this route. The intermediate directories (`create_dir_all`) are not elevated —
/// only the leaf is recreated with the shell (the mismatch of "only the leaf goes through the
/// shell" above does not come back, because long paths do not come down this route).
///
/// # This is not about dropping rename, delete and transfer onto a non-shell route
///
/// By measurement those work even beyond 260, and dropping them would lose Undo (#563), the
/// overwrite confirmation (#576) and shell notifications. For details see
/// `docs/dev/specs/filesystem/path_handling.md` §4.8.
pub fn create_dir(path: &Path, owner: Option<isize>) -> Result<PathBuf, AppError> {
    let path_str = path.to_string_lossy();
    validation::validate_dir_path(&path_str)?;

    let path = crate::domain::virtual_path::normalize_path_buf(path);

    let parent = path
        .parent()
        .ok_or_else(|| AppError::InvalidPath(ErrorDetail::key("error-detail-path-no-parent")))?;
    // The check that the tail is a name (rejects `C:\foo\..` etc.). It is also used to show the
    // collision error, so it is taken and held **once, here**, instead of being derived twice.
    let name = path
        .file_name()
        .ok_or_else(|| AppError::InvalidPath(ErrorDetail::key("error-detail-path-no-name")))?
        .to_string_lossy()
        .into_owned();

    // Create the intermediate directories with std::fs::create_dir_all
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(AppError::Io)?;
    }

    let created = std::fs::create_dir(&path).map_err(|e| match e.kind() {
        // "Already exists" is not a reason to stop, so map it to a dedicated type instead of the
        // raw OS message (`Recoverable` = error toast; for the difference from the old
        // implementation see the documentation above).
        std::io::ErrorKind::AlreadyExists => AppError::AlreadyExists(name.clone()),
        _ => AppError::Io(e),
    });
    match created {
        Ok(()) => Ok(path),
        Err(e) => elevate_create_or(e, parent, &name, NewItemKind::Dir, owner),
    }
}

/// Creates an empty file and returns the path it created.
///
/// **It does not open an existing file** (`create_new`). `File::create` opens an existing file
/// truncated, so if another process creates the same name between deciding the unique name and
/// creating it, the contents are erased, and in a place that needs administrator rights the
/// collision turns into access denied and goes to elevation (#2344) (measurement: for an existing
/// name, `create_new` gives `ERROR_FILE_EXISTS` and `File::create` gives `ERROR_ACCESS_DENIED`).
///
/// The elevation on access denied is the same as [`create_dir`] ([`elevate_create_or`]).
pub fn create_file(
    parent_path: &Path,
    base_name: &str,
    owner: Option<isize>,
) -> Result<PathBuf, AppError> {
    validation::validate_new_file_name(base_name)?;
    // Normalize at the entry like the other crud operations. Joining a drive-relative path (`X:`)
    // as it is makes the return value `X:name` (no separator), which breaks later operations on
    // the new item (#958).
    let parent_path = crate::domain::virtual_path::normalize_path_buf(parent_path);
    let target_path = parent_path.join(base_name);
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target_path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => AppError::AlreadyExists(base_name.to_string()),
            _ => AppError::Io(e),
        });
    match created {
        Ok(_) => Ok(target_path),
        Err(e) => elevate_create_or(e, &parent_path, base_name, NewItemKind::File, owner),
    }
}

/// The kind of thing [`create_with_shell`] creates. The value is the file attribute passed to
/// `NewItem`.
#[derive(Clone, Copy)]
enum NewItemKind {
    Dir,
    File,
}

impl NewItemKind {
    fn attributes(self) -> u32 {
        match self {
            Self::Dir => windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0,
            Self::File => windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
        }
    }
}

/// When creation with `std::fs` failed with `err`, recreates with the shell's `NewItem` if the
/// conditions are met (#2344). If they are not met, returns `err` as it is.
///
/// In a protected place the shell shows "Access to the destination folder was denied [Continue]",
/// and if the user continues, it creates with one UAC prompt (measurement:
/// `elevation_probe::probe_new_item_elevated`). The confirmation and the UAC happen once per
/// creation.
///
/// - Created → returns **the name the shell actually gave**. Even in a protected place an existing
///   name is returned by `std::fs` as `AlreadyExists` and does not come here, but if another
///   process creates the same name while the confirmation is shown, the shell silently creates
///   `name (2)` (measurement).
/// - [Cancel] / [Skip] of the confirmation, or a UAC refusal → [`AppError::OperationCancelled`].
/// - Any other failure → the original `err` (it is mapped to the access-denied wording at the
///   write site; #2343).
fn elevate_create_or(
    err: AppError,
    parent: &Path,
    name: &str,
    kind: NewItemKind,
    owner: Option<isize>,
) -> Result<PathBuf, AppError> {
    let target = parent.join(name);
    if !should_elevate_create(
        &err,
        &target,
        owner,
        crate::infrastructure::network_path::is_network_path,
    ) {
        return Err(err);
    }
    let Some(owner) = owner else {
        return Err(err);
    };
    match create_with_shell(parent, name, kind, owner) {
        NewItemOutcome::Created(actual) => Ok(parent.join(actual)),
        NewItemOutcome::Cancelled => Err(AppError::OperationCancelled),
        NewItemOutcome::Failed | NewItemOutcome::Unconfirmed => Err(err),
    }
}

/// Whether to redo the creation with the shell's `NewItem` (#2344). True only when all of the
/// following hold.
///
/// - **There is an owner** = a creation the user started. The route that creates a destination
///   folder in the middle of a transfer (no owner) is not elevated — the writes of the files that
///   follow cannot be elevated by a direct API, so even if the user approves, it stops midway (the
///   same reasoning as #2347).
/// - **Access denied**. Other failures are not fixed by elevation.
/// - **The path is shorter than `MAX_PATH`**. On a machine that is not long-path aware, `NewItem`
///   breaks (the doc of `create_dir`).
/// - **It contains no name the shell cannot address** (#1706).
/// - **It is not a network location**. Elevation does not fix it (the same line as the mapping of
///   #2343).
///
/// The network check is an argument for the same reason as `write_denied::classify` (CI has no
/// network drive).
fn should_elevate_create(
    err: &AppError,
    target: &Path,
    owner: Option<isize>,
    is_network: impl Fn(&Path) -> bool,
) -> bool {
    use std::os::windows::ffi::OsStrExt;
    const MAX_PATH: usize = 260;
    owner.is_some()
        && write_denied::is_access_denied(err)
        && target.as_os_str().encode_wide().count() < MAX_PATH
        && !win32_path::has_shell_unaddressable_component(target)
        && !is_network(target)
}

/// The outcome of [`create_with_shell`].
#[derive(Debug, PartialEq, Eq)]
enum NewItemOutcome {
    /// Created. The value is the name the shell actually gave.
    Created(std::ffi::OsString),
    /// The shell returned success, but the created item could not be identified. It cannot be put
    /// into the history, so the caller returns the original error (even if it was created, it is
    /// not a target of Undo).
    Unconfirmed,
    Cancelled,
    Failed,
}

/// Folds the outcome of one `NewItem` (#2344). A pure function that does not touch COM.
///
/// Several `PostNewItem` events arrive for one item — in a protected place "elevation required"
/// (`0x80270002`) comes first, and if the user continues and the item is created, `S_OK` and the
/// new item come last (measurement). So the decision is made on **the last event** (the same
/// convention as the outcome of a transfer; `classify_post_item`). If the user refuses UAC, the
/// last event stays "elevation required" and `PerformOperations` returns the cancellation
/// (`0x80270000`) instead (measurement), so that is checked first.
fn new_item_outcome(
    perform_cancelled: bool,
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    captured: &[(PathBuf, PathBuf)],
) -> NewItemOutcome {
    if perform_cancelled {
        return NewItemOutcome::Cancelled;
    }
    match verdicts.last() {
        Some((_, PostItemVerdict::Transferred, _)) => captured
            .last()
            .and_then(|(_, new)| new.file_name())
            .map(|n| NewItemOutcome::Created(n.to_os_string()))
            .unwrap_or(NewItemOutcome::Failed),
        // Although it was `S_OK`, neither a new item nor the actual name arrived (the sink's
        // `new_item_dest` is empty). It may have been created, but **the created item cannot be
        // identified**, so it is not folded into a cancellation. Nor is it inferred from the
        // existence of the requested name — that would put a same-named item that another process
        // created while the confirmation was shown into the history as our own created item, and
        // Undo would delete it (review P2 of PR#2371).
        Some((_, PostItemVerdict::Skipped, 0)) => NewItemOutcome::Unconfirmed,
        // [Skip] is `COPYENGINE_S_USER_IGNORED` (a success code), and nothing is created
        // (measurement).
        Some((_, PostItemVerdict::Skipped, _)) => NewItemOutcome::Cancelled,
        Some((_, PostItemVerdict::Failed, hr)) if win32_error_codes::is_cancelled(*hr) => {
            NewItemOutcome::Cancelled
        }
        _ => NewItemOutcome::Failed,
    }
}

/// Creates `name` under `parent` with `IFileOperation::NewItem` (#2344).
///
/// `FOF_NOERRORUI` is not set — with it the shell does not offer elevation (#1450). An owner is
/// set, so the confirmation attaches to the main window. When the COM preparation fails, it
/// returns `Failed` (the caller returns the original error).
fn create_with_shell(parent: &Path, name: &str, kind: NewItemKind, owner: isize) -> NewItemOutcome {
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let parent_wide = to_wide(parent.as_os_str());
    let name_wide = to_wide(std::ffi::OsStr::new(name));
    // SAFETY: COM is already initialized on the job's worker thread. The strings passed are
    // null-terminated and live for the duration of the call. `file_op` holds the sink until
    // `Unadvise`.
    unsafe {
        let Ok(file_op) = CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL)
        else {
            return NewItemOutcome::Failed;
        };
        let _ = file_op.SetOwnerWindow(HWND(owner as *mut _));
        if file_op
            .SetOperationFlags(FOF_ALLOWUNDO | FOF_SILENT)
            .is_err()
        {
            return NewItemOutcome::Failed;
        }
        let Ok(parent_item) = SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(parent_wide.as_ptr()), None) else {
            return NewItemOutcome::Failed;
        };
        let sink: IFileOperationProgressSink = ProgressSink::with_capture(
            None,
            None,
            Some(TransferCapture {
                captured: captured.clone(),
                verdicts: verdicts.clone(),
            }),
            None,
        )
        .into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);
        let queued = file_op.NewItem(
            &parent_item,
            kind.attributes(),
            PCWSTR(name_wide.as_ptr()),
            PCWSTR::null(),
            None,
        );
        let perform = match queued {
            Ok(()) => file_op.PerformOperations(),
            Err(e) => Err(e),
        };
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        let perform_cancelled = perform
            .as_ref()
            .err()
            .is_some_and(|e| win32_error_codes::is_cancelled(e.code().0 as u32));
        new_item_outcome(perform_cancelled, &verdicts.borrow(), &captured.borrow())
    }
}

/// Renames an item within the same parent folder.
///
/// # Abnormal-name targets do not go through the shell (#1706)
///
/// A name with a trailing period / space and a bare reserved device name **cannot produce an
/// `IShellItem` with any of** `SHCreateItemFromParsingName` / `ILCreateFromPathW` /
/// `SHCreateItemFromRelativeName` (measurement). Only the shell enumeration of the parent folder
/// also returns children with abnormal names, but even if the `IShellItem` made from that is
/// passed to `IFileOperation::RenameItem`, nothing happens with `aborted=true` for a trailing
/// period / space. So the shell route cannot rescue them in principle, and they fall to
/// [`rename_without_shell`].
///
/// **A forward rename does not loosen the validation of the new name.** What passes here is only
/// the direction of "**fixing** an existing abnormal name"; renaming `foo.txt` to `foo.` (=
/// **creating** an abnormal name) is rejected by `validate_new_file_name`
/// ([`RenameIntent::NewName`]). Only when Undo reverts a "fixing rename" (= goes back to an
/// abnormal name that existed before the rename) does it call [`rename_batch`] with
/// [`RenameIntent::RestoreName`], which lets the abnormal name pass with a syntax-only validation
/// (#2366).
///
/// # Run it as a [`rename_batch`] of one item (#2346)
///
/// The division of routes, the flags and the judgment of whether the rename happened are the same
/// as in batch rename. It used to look only at the return value of `PerformOperations`, so when
/// [Skip] was pressed in the confirmation of a place that needs administrator rights, **nothing
/// was renamed yet `Ok` was returned**, and it went into the history as a success (measurement:
/// `elevation_probe`). Judging by the outcome, this is now returned as a cancellation.
pub fn rename(target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
    let outcome = rename_batch(
        &[(target.to_path_buf(), new_name.to_string())],
        RenameIntent::NewName,
        owner,
        None,
        None,
    );
    match outcome.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Renames several items with **one `IFileOperation`** (batch rename; #2346).
///
/// # Why it is gathered into one shell operation
///
/// Calling [`rename`] per item also runs `PerformOperations` as many times as there are items. In a
/// place that needs administrator rights (a rename without `FOF_NOERRORUI`; #1450), the shell's
/// "Administrator permission is required to rename this file" confirmation then appears N times
/// without a parent (owner=0), and UAC appears on every continue. Measurement
/// (`elevation_probe`): when 3 `RenameItem`s are queued and `PerformOperations` runs once, the
/// confirmation appears once with an owner (with "Do this for all current items"), UAC appears
/// once, and all 3 items are renamed.
///
/// # Specification change: it does not stop at a failure
///
/// The shell **continues with the rest** according to the user's choice (skip / continue). The
/// "stop at the first failure" of the default implementation
/// ([`WritableFileSystem::rename_batch`]) does not hold here. The `error` returned is the first
/// failure (or the cancellation), and `renamed` is **only the items that were actually renamed**.
///
/// # How the routes are divided
///
/// **A failure per item is recorded and the rest continues, and the first failure in the order of
/// `items` is returned** (failures before reaching the shell are aligned to the same rule as the
/// shell continuing with the rest).
///
/// - An item whose new name is invalid is a failure ([`RenameIntent::NewName`] uses
///   `validate_new_file_name`). The plan of batch rename has already excluded them, but stopping
///   the whole thing here would leave the normal items of the same batch unrenamed (self-review
///   low). [`RenameIntent::RestoreName`] (the restore destination of Undo) is a name that existed
///   before the rename (such as `dot.`), so only the syntax is validated and the abnormal name
///   passes (#2366).
/// - When the target path, or the new name of the restore destination, cannot be addressed by the
///   shell (the "abnormal name" section of [`rename`]), it is processed first, one item at a time,
///   with [`rename_without_shell`]. If a restore destination of `dot.` were queued to the shell,
///   the trailing period could be dropped and it could turn into another item (`dot`). This route
///   does not set `MOVEFILE_REPLACE_EXISTING`, so if the restore destination already exists it
///   gives `AlreadyExists` and does not overwrite.
/// - The rest is queued into one `IFileOperation` (the flags are the same as [`rename`];
///   `FOF_NOERRORUI` is not set, so the elevation confirmation is shown). An item that could not be
///   queued is a failure. If 0 items could be queued, `PerformOperations` is not called (calling
///   it empty gives `E_UNEXPECTED`; #1450).
///
/// # Whether the rename happened is decided by the sink's outcome
///
/// An item that was [Skip]ped in the shell's error UI **comes back with a success code** but has
/// no new item. Treating it as a success by the return value alone would record in Undo a rename
/// that did not happen (the hole in the standalone [`rename`]). [`rename_batch_indices`] decides
/// by the **last event** of each item.
///
/// [`WritableFileSystem::rename_batch`]: crate::domain::file_system::WritableFileSystem::rename_batch
pub fn rename_batch(
    items: &[(PathBuf, String)],
    intent: RenameIntent,
    owner: Option<isize>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
) -> RenameBatchOutcome {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;
    use crate::infrastructure::local_filesystem::transfer::PairKey;
    use std::sync::atomic::Ordering;

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let notify = |done: usize, name: &str| {
        if let Some(p) = progress {
            p(ProgressInfo {
                total_items: items.len(),
                processed_items: done,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Item,
            });
        }
    };

    let mut renamed: Vec<usize> = Vec::new();
    // The actual destination of each renamed item (#2353). The shell can give a name different from
    // the plan with `FOF_RENAMEONCOLLISION`, so the shell's part is filled from the sink's capture.
    let mut actual_paths: std::collections::HashMap<usize, PathBuf> =
        std::collections::HashMap::new();
    // Items that failed before reaching the shell: (index in items, reason). The rest continues.
    let mut failures: Vec<(usize, AppError)> = Vec::new();
    // Items queued to the shell: (index in items, normalized target).
    let mut shell_items: Vec<(usize, PathBuf)> = Vec::new();
    for (index, (target, new_name)) in items.iter().enumerate() {
        let validated = match intent {
            RenameIntent::NewName => validation::validate_new_file_name(new_name),
            RenameIntent::RestoreName => validation::validate_existing_path_component(new_name),
        };
        if let Err(e) = validated {
            failures.push((index, e));
            continue;
        }
        let target = crate::domain::virtual_path::normalize_path_buf(target);
        // NewName is validated and its new name can always be addressed by the shell, so the latter
        // term only matters for RestoreName. It is written regardless of the intent so that the
        // judgment before queueing to the shell keeps looking at the name itself even if the
        // validation rules change.
        if !win32_path::has_shell_unaddressable_component(&target)
            && win32_path::is_shell_addressable(std::ffi::OsStr::new(new_name))
        {
            shell_items.push((index, target));
            continue;
        }
        if is_cancelled() {
            return RenameBatchOutcome {
                renamed,
                actual_paths,
                error: Some(AppError::OperationCancelled),
            };
        }
        match rename_without_shell(&target, new_name) {
            Ok(()) => {
                renamed.push(index);
                // The own route does not turn a collision into another name (it fails if one
                // exists), so it is as planned.
                actual_paths.insert(
                    index,
                    sibling(&items[index].0, std::ffi::OsStr::new(new_name)),
                );
                notify(renamed.len(), new_name);
            }
            Err(e) => failures.push((index, e)),
        }
    }
    // The first failure is chosen in the order of items (`failures` is pushed before the shell's
    // part, so it is reordered).
    let first_failure = |mut failures: Vec<(usize, AppError)>| {
        failures.sort_by_key(|(i, _)| *i);
        failures.into_iter().next().map(|(_, e)| e)
    };
    if shell_items.is_empty() {
        return RenameBatchOutcome {
            renamed,
            actual_paths,
            error: first_failure(failures),
        };
    }

    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(op) => op,
            Err(e) => {
                return RenameBatchOutcome {
                    renamed,
                    actual_paths,
                    error: Some(AppError::Io(e.into())),
                };
            }
        };

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let cookie = unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        if let Err(e) =
            file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION | FOF_SILENT)
        {
            return RenameBatchOutcome {
                renamed,
                actual_paths,
                error: Some(AppError::Io(e.into())),
            };
        }
        let cancel_ptr = cancel.map(|t| t as *const _);
        let cb_ptr = progress.map(|cb| {
            let p: *const (dyn Fn(ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let capture = Some(TransferCapture {
            captured: captured.clone(),
            verdicts: verdicts.clone(),
        });
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, capture, None).into();
        file_op.Advise(&sink).unwrap_or(0)
    };
    let unadvise = || unsafe {
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
    };

    // An item that could not be queued is recorded as a failure and the rest is queued (the reason
    // reaches the user from `failures`).
    //
    // **The collation key is made at queueing time (before the rename).** `PairKey::of` uses the
    // input string as it is for a path that does not exist, so if it were made after the rename is
    // done and the original path is gone, the key of an input containing an 8.3 short name
    // (`C:\PROGRA~1\…`) would not match the long form the shell returns, and an item that was
    // renamed would be reported as "not renamed" (self-review high. The same reason a transfer
    // makes `src_key` before execution).
    let mut queued: Vec<(usize, PairKey)> = Vec::new();
    for (index, target) in &shell_items {
        let path_wide = to_wide(target.as_os_str());
        let new_name_wide: Vec<u16> = items[*index]
            .1
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let queue_result = unsafe {
            SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(path_wide.as_ptr()), None)
            .and_then(|item| file_op.RenameItem(&item, PCWSTR(new_name_wide.as_ptr()), None))
        };
        match queue_result {
            Ok(()) => queued.push((*index, PairKey::of(target))),
            Err(e) => failures.push((*index, AppError::Io(e.into()))),
        }
    }

    // With 0 items, `PerformOperations` is not called (calling it empty gives `E_UNEXPECTED`;
    // #1450).
    let perform = if queued.is_empty() {
        Ok(())
    } else {
        unsafe { file_op.PerformOperations() }
    };
    unadvise();

    let queued_keys: Vec<PairKey> = queued.iter().map(|(_, k)| k.clone()).collect();
    let (done, first_failed, any_not_transferred) =
        rename_batch_indices(&queued_keys, &verdicts.borrow(), PairKey::of);
    renamed.extend(done.iter().map(|&q| queued[q].0));
    renamed.sort_unstable();
    if let Some((q, hr)) = first_failed {
        failures.push((
            queued[q].0,
            if win32_error_codes::is_cancelled(hr) {
                AppError::OperationCancelled
            } else {
                AppError::Io(
                    windows::core::Error::from_hresult(windows::core::HRESULT(hr as i32)).into(),
                )
            },
        ));
    }

    let error = if is_cancelled()
        || perform
            .as_ref()
            .err()
            .is_some_and(|e| win32_error_codes::is_cancelled(e.code().0 as u32))
    {
        Some(AppError::OperationCancelled)
    } else if let Some(e) = first_failure(failures) {
        Some(e)
    } else if let Err(e) = perform {
        Some(AppError::Io(e.into()))
    } else if any_not_transferred {
        // No failure reason came out but the item was not renamed (the user skipped it in the
        // shell's confirmation, etc.).
        Some(AppError::OperationCancelled)
    } else {
        None
    };
    // Look up the actual name only for items that were renamed (`Transferred`). If there is no
    // capture, it is regarded as the plan.
    for (q, name) in rename_batch_actual_names(&queued_keys, &captured.borrow(), PairKey::of) {
        if done.contains(&q) {
            let index = queued[q].0;
            actual_paths.insert(index, sibling(&items[index].0, &name));
        }
    }
    RenameBatchOutcome {
        renamed,
        actual_paths,
        error,
    }
}

/// `name` under the same parent as `target`. A path without a parent (a root) becomes just `name`.
///
/// The parent is taken from **the path the caller passed** — the shell returns a long-form path,
/// whose string does not match the parent of an input that was passed as an 8.3 short name. If the
/// destination is not answered in the caller's form, the caller's matching (the Undo record and
/// tag following) misses.
fn sibling(target: &Path, name: &std::ffi::OsStr) -> PathBuf {
    match target.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// From the `(src, new item)` pairs the sink captured, looks up the **actual name** of the renamed
/// items (#2353). A pure function that does not touch COM.
///
/// The return value is `(index in queued, actual file name)`. An item that does not appear in the
/// capture, and a capture whose new-item path is empty (it has no name), are not returned — the
/// caller regards them as the plan. If an item has several captures, the last one is used (aligned
/// with how outcomes are folded).
fn rename_batch_actual_names(
    queued_keys: &[super::transfer::PairKey],
    captured: &[(PathBuf, PathBuf)],
    key: impl Fn(&Path) -> super::transfer::PairKey,
) -> Vec<(usize, std::ffi::OsString)> {
    use super::transfer::{Keep, pair_by_spelling};

    let named: Vec<(&PathBuf, &std::ffi::OsStr)> = captured
        .iter()
        .filter_map(|(src, dest)| Some((src, dest.file_name()?)))
        .collect();
    pair_by_spelling(
        queued_keys,
        named.iter().map(|(src, _)| key(src)),
        Keep::Last,
    )
    .into_iter()
    .enumerate()
    .filter_map(|(q, found)| Some((q, named[found?].1.to_os_string())))
    .collect()
}

/// From the outcomes the sink captured, derives the result of a batch rename (#2346). A pure
/// function that does not touch COM.
///
/// - `queued_keys`: the collation keys of the targets queued to the shell (in queued order). They
///   were made **before the rename** (see the note on queueing in [`rename_batch`]). They are not
///   remade here.
/// - `verdicts`: `(src, outcome, hr)` in arrival order. **Several events arrive for the same item**
///   (the real result follows `COPYENGINE_S_PENDING`), so they are folded into **the last event
///   per item** with the same [`fold_verdicts`](super::transfer::fold_verdicts) as a transfer
///   before judging (the convention is not copied to two places).
/// - `key`: the collation key of the path on the outcome side (in production `PairKey::of`).
///
/// The return value is `(the indices in queued of the items that were renamed (ascending), the
/// (index, hr) of the first item that failed (first in queued order), whether any item was not
/// renamed)`. Only `Transferred` counts as renamed — `Skipped` (a success code but no new item),
/// still `Pending`, and no event are not renamed.
fn rename_batch_indices(
    queued_keys: &[super::transfer::PairKey],
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    key: impl Fn(&Path) -> super::transfer::PairKey,
) -> (Vec<usize>, Option<(usize, u32)>, bool) {
    use super::transfer::{Keep, fold_verdicts, pair_by_spelling};

    let last = fold_verdicts(verdicts);
    let found = pair_by_spelling(
        queued_keys,
        last.iter().map(|(src, _, _)| key(src)),
        Keep::Last,
    );
    let mut renamed = Vec::new();
    let mut first_failed = None;
    let mut any_not_transferred = false;
    for (i, found) in found.into_iter().enumerate() {
        match found.map(|at| &last[at]) {
            Some((_, PostItemVerdict::Transferred, _)) => renamed.push(i),
            Some((_, PostItemVerdict::Failed, hr)) => {
                any_not_transferred = true;
                first_failed.get_or_insert((i, *hr));
            }
            _ => any_not_transferred = true,
        }
    }
    (renamed, first_failed, any_not_transferred)
}

/// Returns [`AppError::FileInUse`] if `code` (a Win32/HRESULT error code) means a **sharing
/// violation** (another process has it open exclusively) and the Restart Manager could actually
/// name the holders of `path` (#1348).
///
/// It is placed here as the common helper of the own Win32 routes (`open_write` /
/// `rename_without_shell` / `delete_without_shell`) — if 3 places wrote the judgment separately,
/// the way of extracting the code and the way of folding the holders would drift apart. When the
/// holders cannot be named (the code is not applicable, the query failed, zero holders), it
/// returns [`None`] and the caller uses [`AppError::Io`] as before.
///
/// The reason it uses [`restart_manager::is_sharing_code`] rather than
/// `restart_manager::is_in_use_code` (the broad judgment that includes access denied) is that
/// `FileInUse` is wording that asserts "this app is the cause" — access denied can also come from
/// an ACL, and even when a holder is found it cannot be presumed to be the cause. Access denied
/// stays as the caller's `AppError::Io` as before (#1348 self-review M2).
pub(crate) fn in_use_error(code: Option<u32>, path: &Path) -> Option<AppError> {
    let code = code?;
    if !restart_manager::is_sharing_code(code) {
        return None;
    }
    let holders = restart_manager::locking_processes(path);
    if holders.is_empty() {
        return None;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Some(AppError::FileInUse {
        name,
        apps: crate::domain::file_system::format_lock_holders(&holders),
    })
}

/// Renames an item whose name the shell cannot address, with `MoveFileExW` (#1706).
///
/// **It is also the body of the rename that does not elevate**
/// (`LocalFileSystem::rename_without_elevation`; #2347). It does not go through the shell, so even
/// in a place that needs administrator rights it shows neither the confirmation nor UAC and
/// returns with access denied.
///
/// # It does not overwrite
///
/// `MOVEFILE_REPLACE_EXISTING` is **not set**. With it, an existing item of the same name is
/// erased without even going to the Recycle Bin — the shell route ([`rename`]) numbers
/// automatically with `FOF_RENAMEONCOLLISION`, so it never crushes an existing item in the first
/// place. A collision is returned as [`AppError::AlreadyExists`] (`Recoverable` = error toast),
/// so the user can proceed by typing another name.
///
/// # It does not send `SHChangeNotify`
///
/// On the abnormal-name route, the shell cannot parse the path string of the target to notify
/// (by the time we are in this function we already know it cannot be parsed). It is not sent on
/// the non-elevating rename route either — the app's own list follows through the monitoring
/// derived from `ReadDirectoryChangesW` (#536), so the display is updated even without a
/// notification.
pub(crate) fn rename_without_shell(target: &Path, new_name: &str) -> Result<(), AppError> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};

    // The non-elevating rename route (#2347) arrives with a path built from the unnormalized
    // `dest_dir` typed into the destination dialog (`C:\dst\..\dst` / the drive-relative `C:`).
    // The verbatim form does not resolve `.` / `..`, so normalize first (the abnormal-name route
    // is already normalized, and this is idempotent).
    let target = &crate::domain::virtual_path::normalize_path_buf(target);
    let parent = target
        .parent()
        .ok_or_else(|| AppError::InvalidPath(ErrorDetail::key("error-detail-path-no-parent")))?;
    let dest = parent.join(new_name);

    // The conversion is needed on **both sides**. Even if the destination is an ordinary name, if
    // the parent is an abnormal name the ordinary form does not reach it. The exact form is used
    // only when an abnormal name is included (`existing_item_wide`) — making even ordinary paths
    // exact would miss input like `C:\foo.\bar` that the normal namespace can resolve (#1198).
    let from = win32_path::existing_item_wide(target);
    let to = win32_path::existing_item_wide(&dest);

    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| {
        // Extracting the Win32 code is concentrated in the single
        // [`win32_error_codes::win32_code`]. If it were stripped by hand here as
        // `code().0 as u32 & 0xFFFF`, then when the low 16 bits of an HRESULT that is not
        // FACILITY_WIN32 happened to be 183 / 80, it would wrongly claim "already exists".
        let code = win32_error_codes::win32_code(&e);
        match code {
            Some(code) if code == ERROR_ALREADY_EXISTS.0 || code == ERROR_FILE_EXISTS.0 => {
                AppError::AlreadyExists(new_name.to_string())
            }
            // If in use and the holders can be named, a dedicated type (#1348). The remaining
            // access denied cannot be elevated because it is a direct write. It goes to the
            // dedicated wording (#2343). What is named is the item we tried to rename — the
            // destination name can be a temporary name the user does not know, like the set-aside
            // of a link replacement (`{name}.replaced`; #2347).
            _ => in_use_error(code, target)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e.into()), target)),
        }
    })?;
    Ok(())
}

/// Sends items to the Recycle Bin while capturing and returning, per top-level item, the
/// `(original path, path in the Recycle Bin)` ([`TrashedItem`]) (the Undo foundation of Delete,
/// #563). The path in the Recycle Bin is the key of restoration (the undelete verb).
///
/// The ProgressSink captures the new path in the Recycle Bin, matches it against the original
/// paths of the top-level items, and returns a `Vec<TrashedItem>` (the Post events of the items
/// beneath are excluded by the original-path check).
///
/// [`TrashedItem`]: crate::domain::file_system::TrashedItem
pub fn delete_items(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<crate::domain::file_system::TrashedItem>, AppError> {
    let (outcome, result) =
        delete_items_partial(paths, owner, progress_callback, cancellation_token);
    result.map(|()| outcome.trashed)
}

/// Returns the results for what could be deleted even on failure (#1764). The job layer calls
/// this one — [`delete_items`] discards the results on `Err`, so on a miss or a mid-way cancel
/// **the items that were actually deleted** do not reach the history. This is the single body, and
/// [`delete_items`] is the thin wrapper (the same shape as [`copy_items_partial`]).
///
/// [`copy_items_partial`]: crate::infrastructure::local_filesystem::transfer::copy_items_partial
pub fn delete_items_partial(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    let (report, result) = run_delete(
        paths,
        DeleteMode::Trash,
        owner,
        progress_callback,
        cancellation_token,
        ElevationRetry::Offer,
    );
    let (deleted, trashed) = report.resolve();
    let outcome = DeleteOutcome::from_progress(
        paths,
        deleted,
        report.destroyed_without_identity,
        trashed,
        &result,
    );
    (outcome, result)
}

/// Permanently deletes without going through the Recycle Bin (#862). The only difference from
/// [`delete_items`] is that `FOF_ALLOWUNDO` is removed. No means of restoration remains, so the
/// capture result is not returned.
pub fn delete_items_permanently(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    delete_items_permanently_partial(paths, owner, progress_callback, cancellation_token).1
}

/// The "return the results even on failure" version of permanent deletion (#1764). There is no
/// material for restoration, so [`DeleteOutcome::trashed`] is always empty, and the only part with
/// meaning in the return is [`DeleteOutcome::deleted_any`] — it is needed to put **the very fact
/// that the item was lost in an unrecoverable form** into the history (a pillar of #1758 / #541).
pub fn delete_items_permanently_partial(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    let (report, result) = run_delete(
        paths,
        DeleteMode::Permanent,
        owner,
        progress_callback,
        cancellation_token,
        ElevationRetry::Offer,
    );
    // Permanent deletion has no material for restoration (no path in the Recycle Bin is born), so
    // only the identity and the mark are returned.
    let (deleted, _) = report.resolve();
    let outcome =
        DeleteOutcome::without_material(paths, deleted, report.destroyed_without_identity, &result);
    (outcome, result)
}

/// Permanently deletes without requiring elevation (#2368). It does not do the second pass (#1450;
/// the elevation retry with `FOF_NOERRORUI` removed), so an item in a place only an administrator
/// can write to fails with access denied without showing the elevation confirmation (UAC).
///
/// The first pass (via the shell) is the same as [`delete_items_permanently`], so deleting only
/// the link itself for a reparse point, the naming of holders (#1348) and the classification of
/// `ItemsNotDeletedAccessDenied` do not change. The uses are deleting the set-aside of a link
/// replacement and removing the link in a rollback
/// (`job_manager::jobs::replace_existing_with_link`).
pub fn delete_items_permanently_without_elevation(paths: &[PathBuf]) -> Result<(), AppError> {
    run_delete(
        paths,
        DeleteMode::Permanent,
        None,
        None,
        None,
        ElevationRetry::Never,
    )
    .1
}

/// The reversibility of a deletion. It corresponds to the presence of `FOF_ALLOWUNDO` in
/// `IFileOperation`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteMode {
    /// Send to the Recycle Bin (reversible). The ProgressSink captures the path in the Recycle Bin.
    Trash,
    /// Permanent deletion (irreversible). No path in the Recycle Bin is born, so the capture result
    /// is empty.
    Permanent,
}

/// Whether to allow, for items left over by access denied, the second pass (#1450) that involves
/// the elevation confirmation (UAC).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ElevationRetry {
    /// Do the second pass (ordinary deletion).
    Offer,
    /// Do not do the second pass (#2368). The targets are still computed (the material for the
    /// access-denied classification), but only the elevation retry is not done.
    Never,
}

/// The `(original path, collation key)` of the top-level items snapshotted before the deletion.
type DeleteSrcKeys = Vec<(PathBuf, super::transfer::PairKey)>;

/// The `(original path, path in the Recycle Bin)` captured by the ProgressSink. For a deletion
/// that has no path in the Recycle Bin (permanent deletion, or a send to the Recycle Bin whose
/// capture failed) the second element is an empty path.
type CapturedTrash = Vec<(PathBuf, PathBuf)>;

/// "What was actually done", which [`run_delete`] brings back (#1764).
///
/// It is kept apart from the `Result` because **even when it ends in an error, part of it has
/// been deleted**. If `?` exits first, the deleted items do not reach the history, and the `Z`
/// right after undoes the unrelated operation before it (the same shape as #1720).
struct DeleteReport {
    /// The top-level items snapshotted before the deletion.
    src_keys: DeleteSrcKeys,
    /// The deletion-success events the ProgressSink captured.
    captured: CapturedTrash,
    /// The top-level items deleted by the route that does not go through the shell
    /// ([`delete_without_shell`]). It does not go through `IFileOperation`, so no ProgressSink
    /// event comes out = it does not appear in the capture.
    deleted_without_shell: Vec<PathBuf>,
    /// Whether there was **an actual change whose identity cannot be named**. It is raised from
    /// the difference between the request and what remains when `Advise` did not go through and
    /// not a single item could be captured (it cannot say which was deleted, but it can say that
    /// something was).
    destroyed_without_identity: bool,
}

impl DeleteReport {
    fn new(src_keys: DeleteSrcKeys) -> Self {
        Self {
            src_keys,
            captured: Vec::new(),
            deleted_without_shell: Vec::new(),
            destroyed_without_identity: false,
        }
    }

    /// Splits the capture and the non-shell route into "the top-level items that were deleted" and
    /// "the material for restoration".
    fn resolve(&self) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
        resolve_captured(&self.src_keys, &self.captured, &self.deleted_without_shell)
    }
}

/// Splits the capture into "the top-level items that were deleted" and "the material for
/// restoration" (#1764).
///
/// **There are two criteria for dropping.** The capture also contains the events of the items
/// beneath, so it is narrowed by the collation key of the top level (`PairKey`), and on top of that
/// **only those that have a path in the Recycle Bin** become material — permanent deletion gets no
/// `psinewlycreated`, so the second element is empty.
/// **If the criteria were written in separate functions, fixing only one would leave the other
/// behind** ("count the pair, not the entry point" of #1727), so both are produced in a single
/// scan.
///
/// **What is dropped here is "what has no material", not "what was not deleted".** The fact of
/// deletion remains even without material, so it goes into the identity.
///
/// Each capture is keyed only once (#2042) — see [`resolve_captured_keyed`].
fn resolve_captured(
    src_keys: &[(PathBuf, super::transfer::PairKey)],
    captured: &[(PathBuf, PathBuf)],
    deleted_without_shell: &[PathBuf],
) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
    resolve_captured_keyed(
        src_keys,
        captured,
        deleted_without_shell,
        super::transfer::PairKey::of,
    )
}

/// The body of [`resolve_captured`]. `key` is taken as an argument for the test that counts the
/// number of keying calls to show that the indexing is effective (#2042).
fn resolve_captured_keyed(
    src_keys: &[(PathBuf, super::transfer::PairKey)],
    captured: &[(PathBuf, PathBuf)],
    deleted_without_shell: &[PathBuf],
    key: impl Fn(&Path) -> super::transfer::PairKey,
) -> (Vec<PathBuf>, Vec<crate::domain::file_system::TrashedItem>) {
    use crate::domain::file_system::TrashedItem;
    use crate::infrastructure::local_filesystem::transfer::{Keep, pair_by_spelling};

    let found = pair_by_spelling(
        src_keys.iter().map(|(_, key)| key),
        captured.iter().map(|(src, _)| key(src)),
        Keep::First,
    );

    let mut deleted = deleted_without_shell.to_vec();
    let mut trashed = Vec::new();
    for ((src, _), found) in src_keys.iter().zip(found) {
        let Some(trash) = found.map(|at| &captured[at].1) else {
            continue;
        };
        deleted.push(src.clone());
        if !trash.as_os_str().is_empty() {
            trashed.push(TrashedItem {
                src: src.clone(),
                trash: trash.clone(),
            });
        }
    }
    (deleted, trashed)
}

/// The body of deletion. Returns the collation keys of the top-level items before the deletion (a
/// snapshot) and the `(original path, path in the Recycle Bin)` the ProgressSink captured.
///
/// # Names the shell cannot address take a separate route (#1706)
///
/// An abnormal name (trailing period / space, a bare reserved device name) cannot make an
/// `IShellItem`, so it cannot be deleted with `IFileOperation`. **The Recycle Bin is a shell
/// feature, so an item of this kind cannot in principle be sent to the Recycle Bin** — when it
/// comes in as [`DeleteMode::Trash`], it is not silently turned into a permanent deletion but
/// returned as [`AppError::UntrashableName`] (the caller asks whether to delete it permanently).
fn run_delete(
    paths: &[PathBuf],
    mode: DeleteMode,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    elevation: ElevationRetry,
) -> (DeleteReport, Result<(), AppError>) {
    use crate::infrastructure::local_filesystem::transfer::PairKey;

    let normalized: Vec<PathBuf> = paths
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();

    // Snapshot the collation keys of the top-level items before the deletion (making them long form
    // before the deletion erases the source makes them match the capture side's original paths).
    //
    // **The `src` returned is the very path the caller passed** (only the collation key is made
    // from the normalized form).
    //
    // The caller narrows the record by matching this `src` against the submitted path with
    // `PathBuf` equality (`build_delete_record` / tag following). `Path` equality compares
    // components, so the kind of separator, a trailing separator and `.` never make a difference,
    // but **folding `..` does** — if the normalized form were returned, the match would miss there
    // and "it was deleted but the material cannot be named" = a reversible deletion would fall to
    // not undoable (#1764). It does not implicitly lean on the premise that normalization is the
    // identity.
    let src_keys: DeleteSrcKeys = paths
        .iter()
        .zip(&normalized)
        .map(|(original, norm)| (original.clone(), PairKey::of(norm)))
        .collect();
    let mut report = DeleteReport::new(src_keys);
    let paths = normalized;

    // The capture buffer is held by **the caller**. Even if `?` runs inside, picking it up here
    // after the exit keeps the results up to that point (the linchpin for not discarding results).
    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let result = run_delete_into(
        &mut report,
        &captured,
        &paths,
        mode,
        owner,
        progress_callback,
        cancellation_token,
        elevation,
    );
    report.captured = captured.borrow().clone();
    (report, result)
}

/// The body of [`run_delete`]. The results are written to `report`, and only the result is
/// returned.
///
/// Letting "write the results" and "exit midway" live in the same function makes `?` discard the
/// results, so it takes the write destination as an argument and **permits `?`** (the same
/// technique as `TransferUndoAccumulator`).
#[allow(clippy::too_many_arguments)]
fn run_delete_into(
    report: &mut DeleteReport,
    captured: &Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
    paths: &[PathBuf],
    mode: DeleteMode,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    elevation: ElevationRetry,
) -> Result<(), AppError> {
    use crate::infrastructure::local_filesystem::progress_sink::TransferCapture;

    let (shell_paths, unaddressable): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .iter()
        .cloned()
        .partition(|p| !win32_path::has_shell_unaddressable_component(p));

    if mode == DeleteMode::Trash && !unaddressable.is_empty() {
        return Err(AppError::UntrashableName(display_names(&unaddressable)));
    }

    // Handed to the shell but failed in execution (the return of `PerformOperations`).
    let mut shell_failure: Option<AppError> = None;
    // Targets that could not get as far as being handed to the shell.
    let mut unresolved: Vec<PathBuf> = Vec::new();
    // Whether even one item could be queued to the shell. If none could, **this deletion has caused
    // nothing**.
    let mut queued = 0usize;

    // The outcome buffer used to query the lock holders when a deletion fails (#1348).
    let delete_verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));
    // The top-level paths that succeeded in queueing (`DeleteItem`) (#1348). They are matched
    // against the failures at execution (`Failed` in `verdicts`) to serve as the material for
    // judging whether one cause of a miss is "in use".
    let mut queued_paths: Vec<PathBuf> = Vec::new();
    // The targets sent to the second pass (the elevation retry) = items that were access denied in
    // the first pass (#1450).
    let mut elevation_targets: Vec<PathBuf> = Vec::new();
    // Whether the first pass reported an aborted operation without failing as a whole
    // (`GetAnyOperationsAborted`). "Skip" on the shell's question before a permanent deletion
    // (`FOF_WANTNUKEWARNING`, #3048) ends this way: `PerformOperations()` is `Ok`, the sink reports
    // no failure, and the folder is still there. ("No" on a single-item question and "Cancel"
    // return a cancellation instead, which the `is_cancelled` branch handles.)
    let mut any_aborted = false;

    // If there is nothing at all to hand to the shell, no `IFileOperation` is assembled. Calling
    // `PerformOperations()` empty gives `E_UNEXPECTED`(0x8000FFFF) (measurement).
    if !shell_paths.is_empty() {
        let delete_capture = Some(TransferCapture {
            captured: captured.clone(),
            // The judgment of a miss in the deletion itself is made by "does it still exist" (at
            // the end of `run_delete`), but the code of an item that failed in execution is used to
            // query the Restart Manager (#1348).
            verdicts: delete_verdicts.clone(),
        });

        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation = unsafe {
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
                .map_err(|e| AppError::Io(e.into()))?
        };

        let cookie = unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            let ask = asks_before_permanent(
                mode,
                &shell_paths,
                crate::infrastructure::local_filesystem::drive_type,
            );
            file_op
                .SetOperationFlags(delete_flags(mode, true, ask))
                .map_err(|e| AppError::Io(e.into()))?;

            let cancel_ptr = cancellation_token.map(|t| t as *const _);
            let cb_ptr = progress_callback.map(|cb| {
                let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
                std::mem::transmute(p)
            });
            // A deletion does not transfer bytes, so no total byte count is given (no speed or
            // remaining time is shown).
            let sink: IFileOperationProgressSink =
                ProgressSink::with_capture(cancel_ptr, cb_ptr, delete_capture, None).into();
            file_op.Advise(&sink).unwrap_or(0)
        };

        // **Skipped targets are counted and brought back.** If even one item could be queued,
        // `PerformOperations()` succeeds, so discarding the items that fell here would make "it was
        // deleted yet remains" silent (review finding P2 of PR#1721). The same goes for a failure
        // of `DeleteItem`.
        for path in &shell_paths {
            let path_wide = to_wide(path.as_os_str());
            let failure = unsafe {
                match SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(path_wide.as_ptr()), None)
                {
                    // What can be rejected by the form of the name was separated above, so what
                    // comes here is a runtime reason such as the entity having disappeared before
                    // the deletion.
                    Err(e) => Some(("cannot be resolved", e.code())),
                    Ok(shell_item) => match file_op.DeleteItem(&shell_item, None) {
                        Ok(()) => {
                            queued += 1;
                            queued_paths.push(path.clone());
                            None
                        }
                        Err(e) => Some(("cannot be queued", e.code())),
                    },
                }
            };
            if let Some((reason, code)) = failure {
                log::warn!("skipping the deletion target because it {reason}: {path:?} ({code:?})");
                unresolved.push(path.clone());
            }
        }

        // If not even one item could be queued, `PerformOperations()` is not called (calling it
        // empty gives `E_UNEXPECTED`(0x8000FFFF), and the user gets only an error whose reason is
        // unclear). The failure in that case is held in full by `unresolved`, so nothing is added
        // here.
        if queued > 0 {
            shell_failure = unsafe {
                let op_res = file_op.PerformOperations();
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
                match op_res {
                    Ok(()) => {
                        any_aborted = file_op
                            .GetAnyOperationsAborted()
                            .map(|b| b.as_bool())
                            .unwrap_or(false);
                        None
                    }
                    Err(e) => {
                        let code = e.code().0 as u32;
                        if win32_error_codes::is_cancelled(code) {
                            return Err(AppError::OperationCancelled);
                        }
                        Some(AppError::Io(e.into()))
                    }
                }
            };

            // The second pass (#1450). The first pass uses `FOF_NOERRORUI`, so an item in a place
            // only an administrator can write to is left silently with
            // `COPYENGINE_E_ACCESS_DENIED_SRC` without the shell offering elevation. Only those
            // items are reassembled without `FOF_NOERRORUI` and left to the shell's elevation
            // confirmation (UAC). In-use items (sharing violations) are not targeted — to keep the
            // automatic skip and the naming of holders of #1348.
            let cancelled =
                cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed));
            if shell_failure.is_none() && !cancelled {
                elevation_targets = elevation_retry_targets(
                    &queued_paths,
                    &delete_verdicts.borrow(),
                    crate::infrastructure::local_filesystem::query::exists,
                    crate::infrastructure::local_filesystem::transfer::PairKey::of,
                );
                let retry = elevation_retry_to_run(elevation, &elevation_targets);
                if !retry.is_empty() {
                    shell_failure = run_elevated_delete_retry(
                        retry,
                        mode,
                        owner_hwnd,
                        progress_callback,
                        cancellation_token,
                        TransferCapture {
                            captured: captured.clone(),
                            verdicts: delete_verdicts.clone(),
                        },
                    );
                }
            }
        } else {
            unsafe {
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
            }
        }
    }

    // Even if the shell side fails, the targets of the non-shell route can be deleted
    // independently. The order is pinned to "shell → non-shell" because permanently deleting first
    // and then failing on the shell side would leave a state where **only the unrecoverable side
    // was deleted first**.
    //
    // This route does not go through `IFileOperation`, so no ProgressSink event comes out. The
    // deleted items are received directly (measuring by the capture count would turn into
    // "nothing happened").
    let (unshell_deleted, unshell_result) =
        delete_without_shell(&unaddressable, cancellation_token);
    report.deleted_without_shell = unshell_deleted;
    unshell_result?;

    if let Some(err) = shell_failure {
        return Err(err);
    }
    // After deleting what could be deleted, **return the misses by name**. If this were `Ok`, the
    // caller would treat everything as deleted (and it would go into the history), and the user
    // would be left with only "it was deleted yet remains" (review finding P2 of PR#1721). The
    // capture of `TrashedItem` (= the Undo of this deletion) is lost, but what was deleted is in
    // the Recycle Bin, so a means of restoration remains — telling is chosen over silently
    // claiming success.
    //
    // **What counts as a miss changes with "whether even one item could be queued".**
    //
    // - Not even one queued: this deletion has **caused nothing**, so even if the entity had
    //   disappeared, it tells the user that not a single request went through (the old
    //   implementation made it an error through the `E_UNEXPECTED` that an empty
    //   `PerformOperations()` returns. The result was the same, but the reason did not reach the
    //   user).
    // - Some queued: most of the reasons for failing to queue are that **the entity disappeared
    //   before the deletion**, and in that case the state the user wanted already holds. It is
    //   narrowed with [`still_present`] to only what actually remains (so a modal is not shown
    //   every time for the everyday race where the list and the entity merely drifted apart).
    let delete_failures: Vec<(PathBuf, u32)> = delete_verdicts
        .borrow()
        .iter()
        .filter(|(_, verdict, _)| *verdict == PostItemVerdict::Failed)
        .map(|(path, _, code)| (path.clone(), *code))
        .collect();

    // An abort the user asked for through the cancellation token is not a miss to report.
    let cancelled_by_token =
        cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed));
    let survived = match miss_candidates(
        queued,
        !delete_failures.is_empty(),
        any_aborted && !cancelled_by_token,
        unresolved,
        &queued_paths,
    ) {
        MissCandidates::Certain(paths) => paths,
        MissCandidates::IfStillPresent(paths) => still_present(paths),
    };
    if !survived.is_empty() {
        // Even with a miss, it is not certain that **all the rest were deleted**. The mark is
        // raised from the difference between the request and what remains (evidence that does not
        // depend on the capture, in case `Advise` did not go through and not a single item could be
        // captured), and in addition, if even one item was captured in `captured`, it is regarded
        // as having results — `survived` also contains "top-level paths that were queued and then
        // failed in execution" (#1348), so in the case where only the items under a folder were
        // deleted and the folder itself remains because of a lock, `survived.len()` equals
        // `paths.len()` and the difference alone would overlook the results beneath. Which were
        // deleted cannot be said from `captured` — here only the mark "there were some results" is
        // raised.
        if survived.len() < paths.len() || !captured.borrow().is_empty() {
            report.destroyed_without_identity = true;
        }

        // For what could be queried from the Restart Manager, the holders are named (#1348). If
        // they cannot be obtained, it falls to the conventional generic wording
        // (`ItemsNotDeleted`).
        let holders = restart_manager::holders_for_failures(&delete_failures);
        let apps = (!holders.is_empty()).then(|| {
            holders
                .iter()
                .map(|(path, holders)| {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    format!(
                        "{name}: {}",
                        crate::domain::file_system::format_lock_holders(holders)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        // If an item that became a target of the second pass (= was access denied) remains, it can
        // be said to be a permissions problem.
        let any_access_denied = survived.iter().any(|s| elevation_targets.contains(s));
        return Err(residue_error(
            display_names(&survived),
            apps,
            any_access_denied,
        ));
    }

    Ok(())
}

/// Which targets a deletion reports as misses ([`miss_candidates`]).
#[derive(Debug, PartialEq, Eq)]
enum MissCandidates {
    /// Reported as they are (nothing was queued, so nothing happened to any of them).
    Certain(Vec<PathBuf>),
    /// Reported only if they still exist ([`still_present`]).
    IfStillPresent(Vec<PathBuf>),
}

/// The decision of what counts as a miss in [`run_delete_into`], split out so that it can be
/// pinned without the shell.
///
/// - Nothing queued: this deletion caused nothing, so every unresolved target is a miss.
/// - A failure outcome in execution (#1348) **or an aborted operation without one** (#3048): the
///   queued top-level paths join the unresolved ones and are checked for still existing. The abort
///   is how "Skip" on the shell's "delete permanently?" question ends (`FOF_WANTNUKEWARNING`):
///   `PerformOperations()` returns `Ok`, the sink reports no failure, and the folder stays.
///   Leaving the queued paths out would return `Ok` for it — every caller would take it as gone,
///   and a cross-FS move would record a reversible Move whose source still exists.
/// - Otherwise only the unresolved targets are checked (a queued item that is gone is what the
///   user wanted).
fn miss_candidates(
    queued: usize,
    any_failure: bool,
    any_aborted: bool,
    unresolved: Vec<PathBuf>,
    queued_paths: &[PathBuf],
) -> MissCandidates {
    if queued == 0 {
        MissCandidates::Certain(unresolved)
    } else if any_failure || any_aborted {
        let mut candidates = unresolved;
        candidates.extend(queued_paths.iter().cloned());
        MissCandidates::IfStillPresent(candidates)
    } else {
        MissCandidates::IfStillPresent(unresolved)
    }
}

/// The `IFileOperation` flags of a deletion. `no_error_ui` is the only difference between the
/// first pass (with `FOF_NOERRORUI`) and the second pass (without) (#1450).
///
/// `ask_before_permanent` adds `FOF_WANTNUKEWARNING` (#3048); it is decided by
/// [`asks_before_permanent`].
fn delete_flags(
    mode: DeleteMode,
    no_error_ui: bool,
    ask_before_permanent: bool,
) -> FILEOPERATION_FLAGS {
    let mut flags = FOF_NOCONFIRMATION | FOF_SILENT;
    if no_error_ui {
        flags |= FOF_NOERRORUI;
    }
    match mode {
        DeleteMode::Trash if ask_before_permanent => flags | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING,
        DeleteMode::Trash => flags | FOF_ALLOWUNDO,
        DeleteMode::Permanent => flags,
    }
}

/// Whether a send to the Recycle Bin asks the shell to confirm before it turns an item into a
/// permanent deletion (`FOF_WANTNUKEWARNING`, #3048).
///
/// `FOF_NOCONFIRMATION` (the app shows its own confirmation) also silences the shell's "this cannot
/// go to the Recycle Bin — delete it permanently?" question, and the shell then **deletes
/// permanently without a word**. Measured case (Windows 11 26300 / local NTFS, 2026-11-15): a
/// folder whose own path is short but whose descendants reach `MAX_PATH` vanished without reaching
/// the Recycle Bin. With `FOF_WANTNUKEWARNING` the shell shows "Delete Folder — the folder contains
/// items whose names are too long for the Recycle Bin" (from a descendant of 260 code units; 259
/// is recycled without a question); "Yes" deletes it. Declining keeps it: alone the question
/// offers Yes / No and No cancels the operation; with other items queued it offers Yes / Skip /
/// Cancel — Skip deletes the rest and returns `Ok` with no failure outcome, which only
/// `GetAnyOperationsAborted` tells ([`miss_candidates`] turns it into a miss), and Cancel cancels.
/// Every ending is an error for the caller, never "gone". Spotting that case
/// ourselves would mean walking every subtree before the delete.
///
/// An item **whose own path** reaches `MAX_PATH` is deleted permanently even with this flag (no
/// question is shown). That case is kept away from this route before the confirmation instead
/// ([`WritableFileSystem::can_move_to_trash`]).
///
/// The flag is not specific to path length: the shell asks about **any** item it is about to
/// destroy instead of recycling (by its documentation; only the length case was measured). That
/// is the intended reading — a send to the Recycle Bin must not silently become a permanent
/// deletion for any reason.
///
/// It is decided once per operation. Only a request that has an item on a location **with** a
/// Recycle Bin asks; on a UNC path or a network / removable drive every item is "not recyclable",
/// so a request made only of those (the Virtual Trash turned off, #1434, or a route that does not
/// use it) keeps its old silent permanent deletion. A request mixing both kinds asks about the
/// network items too.
///
/// [`WritableFileSystem::can_move_to_trash`]:
///     crate::domain::file_system::WritableFileSystem::can_move_to_trash
fn asks_before_permanent(
    mode: DeleteMode,
    paths: &[PathBuf],
    drive_type: impl Fn(char) -> u32,
) -> bool {
    mode == DeleteMode::Trash
        && paths.iter().any(|p| {
            !crate::infrastructure::local_filesystem::location_lacks_recycle_bin(
                &p.to_string_lossy(),
                &drive_type,
            )
        })
}

/// The flags of the elevation retry (the second pass). Removes only `FOF_NOERRORUI` from the first
/// pass (#1450). When the error UI appears, the shell handles the "Administrator permission is
/// required" confirmation and UAC by itself.
fn elevated_retry_flags(mode: DeleteMode, ask_before_permanent: bool) -> FILEOPERATION_FLAGS {
    delete_flags(mode, false, ask_before_permanent)
}

/// The top-level items **left by access denied (`COPYENGINE_E_ACCESS_DENIED_SRC`)** in the first
/// pass (#1450).
///
/// Those whose own or beneath Failed outcome has that code and for which `present` is true (they
/// actually remain). Other reasons such as sharing violations are not included (they are left to
/// the route of naming holders in #1348). The order is the `queued_paths` order.
///
/// **The check is done with `key` (`PairKey::of` in production).** `queued_paths` is in the form
/// of the input (case and 8.3 short names can differ from the entity), and the outcome side is the
/// long form the shell returns with `SIGDN_FILESYSPATH`, so a raw `starts_with` would miss and the
/// second pass would silently not run (self-review M1). Whether something is beneath is decided
/// by a prefix match of the folded key at a **component boundary** (`\`) — so that `a` does not
/// become beneath `ab`.
///
/// **Each denied outcome goes to one item, the one spelled closest to it** (#3400), with the same
/// rules as the owner of a transfer row ([`owner_among`](super::transfer::owner_among)). The
/// folded key alone cannot tell apart `a.txt` and `A.txt` in a case-sensitive folder: when
/// `a.txt` was denied and `A.txt` was in use, both would enter the second pass, and the shell
/// would show its "File In Use" prompt for `A.txt`. When the items were also submitted nested
/// (`Box` and `Box\inner`), one item is taken per level, since each of them remains.
fn elevation_retry_targets(
    queued_paths: &[PathBuf],
    verdicts: &[(PathBuf, PostItemVerdict, u32)],
    present: impl Fn(&Path) -> bool,
    key: impl Fn(&Path) -> super::transfer::PairKey,
) -> Vec<PathBuf> {
    use super::transfer::owner_among;

    let mut denied = verdicts.iter().filter(|(_, verdict, code)| {
        *verdict == PostItemVerdict::Failed
            && *code == win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC
    });
    // Keying is a system call (`GetLongPathNameW`; #2042), so nothing is keyed without a denial.
    let Some(first) = denied.next() else {
        return Vec::new();
    };
    let tops: Vec<&Path> = queued_paths.iter().map(PathBuf::as_path).collect();
    let keys: Vec<_> = tops.iter().map(|top| key(top)).collect();
    let mut owned = vec![false; tops.len()];
    for (path, _, _) in std::iter::once(first).chain(denied) {
        let path_key = key(path);
        // Only the items that are the denied path or above it by the folded key take part; the
        // rest are left out once, without copying a key.
        let mut shallower: Vec<usize> = (0..tops.len())
            .filter(|&i| keys[i].folded_rest(&path_key).is_some())
            .collect();
        // An item above the owner that was also submitted (a nested selection) is left with the
        // denied child too, so one owner is taken per level, each by the same rules.
        loop {
            let level_tops: Vec<&Path> = shallower.iter().map(|&i| tops[i]).collect();
            let level_keys: Vec<_> = shallower.iter().map(|&i| &keys[i]).collect();
            let Some((at, _)) = owner_among(&level_tops, &level_keys, path, &path_key) else {
                break;
            };
            let at = shallower[at];
            owned[at] = true;
            let depth = keys[at].folded_len();
            shallower.retain(|&i| keys[i].folded_len() < depth);
        }
    }
    queued_paths
        .iter()
        .zip(owned)
        .filter(|(top, owned)| *owned && present(top))
        .map(|(top, _)| top.clone())
        .collect()
}

/// The targets actually deleted again in the second pass (the elevation retry) (#2368). Empty for
/// `Never`.
///
/// `targets` (the result of [`elevation_retry_targets`]) itself is not discarded even for `Never`
/// — it is the material for saying "it was access denied" in the report of misses (the
/// `any_access_denied` of [`residue_error`]). What is separated here is only the execution of the
/// retry.
fn elevation_retry_to_run(elevation: ElevationRetry, targets: &[PathBuf]) -> &[PathBuf] {
    match elevation {
        ElevationRetry::Offer => targets,
        ElevationRetry::Never => &[],
    }
}

/// Chooses the report of misses (#1348 / #1450). `ItemsNotDeletedInUse` if the holders can be
/// named, `ItemsNotDeletedAccessDenied` if they cannot be named and there was access denied,
/// `ItemsNotDeleted` if neither.
fn residue_error(names: String, apps: Option<String>, any_access_denied: bool) -> AppError {
    match apps {
        Some(apps) if !apps.is_empty() => AppError::ItemsNotDeletedInUse { names, apps },
        _ if any_access_denied => AppError::ItemsNotDeletedAccessDenied(names),
        _ => AppError::ItemsNotDeleted(names),
    }
}

/// The second pass: deletes only `targets` again without `FOF_NOERRORUI` (#1450).
///
/// Even if the user cancels / skips, it does not become `OperationCancelled` (because there was
/// what could be deleted in the first pass). The remaining items flow into the caller's report of
/// misses. Returns only a `PerformOperations` failure other than a cancel.
fn run_elevated_delete_retry(
    targets: &[PathBuf],
    mode: DeleteMode,
    owner_hwnd: HWND,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    capture: crate::infrastructure::local_filesystem::progress_sink::TransferCapture,
) -> Option<AppError> {
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(op) => op,
            Err(e) => return Some(AppError::Io(e.into())),
        };
    let cookie = unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        let ask = asks_before_permanent(
            mode,
            targets,
            crate::infrastructure::local_filesystem::drive_type,
        );
        if let Err(e) = file_op.SetOperationFlags(elevated_retry_flags(mode, ask)) {
            return Some(AppError::Io(e.into()));
        }
        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, Some(capture), None).into();
        file_op.Advise(&sink).unwrap_or(0)
    };

    let mut queued = 0usize;
    for path in targets {
        let path_wide = to_wide(path.as_os_str());
        let queued_ok = unsafe {
            SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(path_wide.as_ptr()), None)
            .ok()
            .is_some_and(|item| file_op.DeleteItem(&item, None).is_ok())
        };
        if queued_ok {
            queued += 1;
        } else {
            log::warn!("cannot queue the elevation retry target: {path:?}");
        }
    }

    let failure = if queued > 0 {
        unsafe {
            match file_op.PerformOperations() {
                Ok(()) => None,
                Err(e) if win32_error_codes::is_cancelled(e.code().0 as u32) => None,
                Err(e) => Some(AppError::Io(e.into())),
            }
        }
    } else {
        None
    };
    // A "cancel" in the shell's confirmation is folded above, but **the app's "abort" is returned
    // as an abort** (self-review low-2). If it were folded, the user would be told "Administrator
    // permission is required" even though they aborted.
    let failure =
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            Some(AppError::OperationCancelled)
        } else {
            failure
        };
    unsafe {
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
    }
    failure
}

/// Keeps only the targets, among those that could not be queued, that **still exist**.
///
/// # "Could not be queued" and "was not deleted" are different things
///
/// Most of the reasons for failing to queue are that **the entity disappeared before the
/// deletion**, and in that case the state the user wanted (gone) already holds. Telling them
/// "it was not deleted" is contrary to fact, and a modal would appear every time for the everyday
/// race where the list and the entity merely drifted apart. Only the targets **that really
/// remained** because of a lock or permissions are reported.
///
/// The judgment is delegated to [`crate::infrastructure::local_filesystem::query::exists`]
/// because it is the file system's own definition of "exists" (an abnormal name gets the same
/// answer).
fn still_present(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| crate::infrastructure::local_filesystem::query::exists(p))
        .collect()
}

/// Permanently deletes items whose names the shell cannot address (#1706).
///
/// # A reparse point is not followed into its contents
///
/// Applying `remove_dir_all` to a junction / symbolic-link directory goes, depending on the
/// implementation, to delete **the entity of the link target**. It looks at the attributes and
/// removes only the link itself (for the same reason as #1402, the judgment uses
/// `symlink_metadata` = a query that does not follow the link).
///
/// It does not report progress. Only abnormal-name items come down this route and their number is
/// small, and the progress dialog is created only at the first notification
/// (`docs/dev/specs/ui/dialogs/progress.md`), so without a notification no dialog appears. Only
/// the cancel is checked at the boundary between items.
/// The return value is `(the top-level items that were deleted, the result)` (#1764). If it exited
/// with `?`, **what had been deleted up to that point** would not be conveyed, and an unrecoverable
/// deletion would drop out of the history. It returns paths rather than a count because the
/// consumers (narrowing the history, tag following) need **which ones were deleted**.
fn delete_without_shell(
    paths: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (Vec<PathBuf>, Result<(), AppError>) {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let mut deleted: Vec<PathBuf> = Vec::new();
    for path in paths {
        if cancellation_token.is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed)) {
            return (deleted, Err(AppError::OperationCancelled));
        }
        // `std::fs` attaches `\\?\` by itself, but that conversion presupposes resolution in the
        // normal namespace and does not reach a name with a trailing period / space. Convert first
        // to the form that points at the name itself, and pass that.
        let exact = win32_path::exact_path(path);
        let meta = match std::fs::symlink_metadata(&exact) {
            Ok(meta) => meta,
            Err(e) => return (deleted, Err(AppError::Io(e))),
        };
        let is_reparse = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;

        let removed = if meta.is_dir() {
            if is_reparse {
                std::fs::remove_dir(&exact)
            } else {
                std::fs::remove_dir_all(&exact)
            }
        } else {
            std::fs::remove_file(&exact)
        };
        if let Err(e) = removed {
            // If in use and the holders can be named, a dedicated type (#1348). The remaining
            // access denied cannot be elevated because it is a direct deletion. It goes to the
            // dedicated wording (#2343).
            let code = e.raw_os_error().map(|c| c as u32);
            let err = in_use_error(code, path)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path));
            return (deleted, Err(err));
        }
        deleted.push(path.clone());
    }
    (deleted, Ok(()))
}

/// Rewrites the creation / modification / access times of the given path.
///
/// When the target is a reparse point (a junction / symbolic link), it changes the times of **the
/// link itself** and does not touch the entity of the link target (#1402). Removing
/// `FILE_FLAG_OPEN_REPARSE_POINT` would rewrite the entity of the link target = an accident that
/// unintentionally alters the link target's data, so this flag is mandatory. It is a flag that is
/// ignored for a path that is not a reparse point, so the behavior for ordinary files /
/// directories does not change.
pub fn update_timestamps(
    path: &Path,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    _owner: Option<isize>,
) -> Result<(), AppError> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };

    let path = resolved_target(path);
    // `CreateFileW` is a kernel32 file API. Without `\\?\` it cannot open beyond `MAX_PATH`
    // (#1327). The target is an existing item held from the list, so `existing_item_wide`
    // (#1727) — with the default conversion the abnormal name `dot.` resolves to the neighbor
    // `dot`, and **it rewrites the neighbor's times and returns `Ok`**.
    let path_wide = win32_path::existing_item_wide(&path);

    // A time that does not convert is refused, not dropped: dropping it left that kind unchanged
    // and `SetFileTime` still succeeded, so the change reported success without doing anything
    // (#3457). A FILETIME holds every date a `SystemTime` does, so this is a guard.
    //
    // The first tick of 1601 is refused too: `SetFileTime` reads a FILETIME of 0 as "leave this
    // time unchanged", the same silent success.
    let to_filetime = |t: Option<SystemTime>| {
        t.map(|t| match system_time_to_filetime(t) {
            Ok(ft) if ft.dwLowDateTime != 0 || ft.dwHighDateTime != 0 => Ok(ft),
            // Not `InvalidPath`: its "Invalid path:" prefix reads as a problem with the item, not
            // the date. The same form as the SFTP range check.
            _ => Err(AppError::Io(
                ErrorDetail::key("error-detail-invalid-timestamp")
                    .into_io(std::io::ErrorKind::InvalidInput),
            )),
        })
        .transpose()
    };
    let created_ft = to_filetime(created)?;
    let modified_ft = to_filetime(modified)?;
    let accessed_ft = to_filetime(accessed)?;

    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            // BACKUP_SEMANTICS is for opening directories, and OPEN_REPARSE_POINT is for opening
            // the link itself rather than the link target (#1402).
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .map_err(|e| AppError::Io(e.into()))?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        let result = SetFileTime(
            handle,
            created_ft.as_ref().map(|f| f as *const _),
            accessed_ft.as_ref().map(|f| f as *const _),
            modified_ft.as_ref().map(|f| f as *const _),
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);

        result.map_err(|e| AppError::Io(e.into()))?;
    }

    Ok(())
}

/// Reads the creation / modification / access times of the given path (#939).
///
/// `FileItem` holds only `last_modified`, so this is the only route to get all kinds including the
/// creation / access times. It is used for the initial values shown in the dialog and for
/// capturing the old values for Undo. When an individual time cannot be obtained (unsupported
/// platform, etc.), only that kind is `None`.
///
/// For a reparse point it returns the times of **the link itself** (`symlink_metadata`, #1402).
/// The write side [`update_timestamps`] targets the link itself, so the targets of reading and
/// writing must be aligned (if it followed the link, Undo would write the link target's old values
/// into the link itself). The list's `last_modified` also comes from `FindFirstFileW` = the times
/// of the link itself, so it matches the display too.
///
/// `std::fs` goes through the normal namespace, so it goes through **the same entry as the write
/// side** (`existing_item_path`) (#1727). If only this were left at the default, the dialog of an
/// abnormal-name item would show **the neighbor's times** as initial values, and the old values of
/// Undo would also be the neighbor's — after the write side is fixed, those old values would be
/// written back **to the intended item** (before the fix, both reading and writing were the
/// neighbor, so only the round trip happened to be consistent).
pub fn read_timestamps(
    path: &Path,
) -> Result<crate::domain::file_system::FileTimestamps, AppError> {
    let meta = std::fs::symlink_metadata(resolved_item_path(path)).map_err(AppError::Io)?;
    Ok(crate::domain::file_system::FileTimestamps {
        created: meta.created().ok(),
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
    })
}

/// Removes one empty directory (#2029). `std::fs::remove_dir` always fails when the directory is
/// not empty, so it rides directly on that primitive — `remove_dir_all` is not used (it would
/// delete the children).
///
/// A reparse point (junction / symbolic link) is excluded because it is removed even when the link
/// target is not empty (the judgment uses `symlink_metadata` = a query that does not follow the
/// link; the same reason as `delete_without_shell`).
///
/// The target is an **existing item held from the enumeration**, so it goes through
/// [`resolved_item_path`] (#1727). Passed in the normal namespace as it is, `C:\dir\dot.` resolves
/// to `C:\dir\dot`, and the cleanup of a container with a trailing period could delete **the
/// neighbor the user did not choose** (if it is empty it is deleted and `Ok` is returned). The
/// same converted path is passed to **both** the judgment and the deletion — with only one of
/// them, the item judged and the item deleted would be different things (review P1 of PR#2064).
pub fn remove_empty_dir(path: &Path) -> Result<(), AppError> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let path = resolved_item_path(path);
    let meta = std::fs::symlink_metadata(&path).map_err(AppError::Io)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(AppError::InvalidPath(ErrorDetail::key(
            "error-detail-reparse-not-removed",
        )));
    }
    std::fs::remove_dir(&path).map_err(AppError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied() -> AppError {
        AppError::Io(std::io::Error::from_raw_os_error(5))
    }

    fn local(_: &Path) -> bool {
        false
    }

    /// #2344: The elevation recreation happens only when **all** conditions are met. Removing any
    /// one of them makes it false.
    #[test]
    fn should_elevate_create_requires_every_condition() {
        let short = Path::new(r"C:\Program Files\new");
        assert!(should_elevate_create(&denied(), short, Some(1), local));
        // An access denied expressed as an HRESULT (what `windows::core::Error` converted to up
        // to windows-rs 0.62) is also picked up.
        let hr = AppError::Io(std::io::Error::from_raw_os_error(0x8007_0005_u32 as i32));
        assert!(should_elevate_create(&hr, short, Some(1), local));

        // No owner (a creation in the middle of a transfer).
        assert!(!should_elevate_create(&denied(), short, None, local));
        // Anything other than access denied.
        let other = AppError::Io(std::io::Error::from_raw_os_error(32));
        assert!(!should_elevate_create(&other, short, Some(1), local));
        assert!(!should_elevate_create(
            &AppError::AlreadyExists("new".into()),
            short,
            Some(1),
            local
        ));
        // A network location.
        assert!(!should_elevate_create(&denied(), short, Some(1), |_| true));
        // A name the shell cannot address (#1706).
        assert!(!should_elevate_create(
            &denied(),
            Path::new(r"C:\Program Files\new."),
            Some(1),
            local
        ));
        // Exactly MAX_PATH (259 passes and 260 does not).
        let at = |len: usize| PathBuf::from(format!(r"C:\{}", "a".repeat(len - 3)));
        assert!(should_elevate_create(&denied(), &at(259), Some(1), local));
        assert!(!should_elevate_create(&denied(), &at(260), Some(1), local));
    }

    const REQUIRES_ELEVATION: u32 = 0x8027_0002;

    fn verdict(hr: u32, has_dest: bool) -> (PathBuf, PostItemVerdict, u32) {
        (
            PathBuf::from(r"C:\p"),
            win32_error_codes::classify_post_item(hr, has_dest),
            hr,
        )
    }

    /// #2344: The measured sequence — "elevation required" arrives twice, and if the user continues
    /// and it is created, S_OK and the new item come last. If it became another name through a
    /// collision, that name is returned.
    #[test]
    fn new_item_outcome_takes_the_last_event() {
        let v = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(REQUIRES_ELEVATION, false),
            verdict(0, true),
        ];
        let c = [(PathBuf::from(r"C:\p"), PathBuf::from(r"C:\p\folder (2)"))];
        assert_eq!(
            new_item_outcome(false, &v, &c),
            NewItemOutcome::Created("folder (2)".into())
        );
    }

    /// #2344: [Cancel] and [Skip] of the confirmation, and a UAC refusal, are cancellations. All
    /// are measured sequences.
    #[test]
    fn new_item_outcome_folds_declines_to_cancelled() {
        // [Cancel]: the last event is 0x80270000.
        let cancel = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(0x8027_0000, false),
        ];
        assert_eq!(
            new_item_outcome(false, &cancel, &[]),
            NewItemOutcome::Cancelled
        );
        // [Skip]: `PerformOperations` is Ok, and the last is COPYENGINE_S_USER_IGNORED.
        let skip = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(0x0027_0005, false),
        ];
        assert_eq!(
            new_item_outcome(false, &skip, &[]),
            NewItemOutcome::Cancelled
        );
        // UAC refusal: the last stays "elevation required", and `PerformOperations` returns the
        // cancellation.
        let denied = [
            verdict(REQUIRES_ELEVATION, false),
            verdict(REQUIRES_ELEVATION, false),
        ];
        assert_eq!(
            new_item_outcome(true, &denied, &[]),
            NewItemOutcome::Cancelled
        );
    }

    /// #2344: A failure that is not a cancellation, or no events, is `Failed` (the caller returns
    /// the original access denied).
    #[test]
    fn new_item_outcome_other_failures_are_failed() {
        let v = [verdict(REQUIRES_ELEVATION, false)];
        assert_eq!(new_item_outcome(false, &v, &[]), NewItemOutcome::Failed);
        assert_eq!(new_item_outcome(false, &[], &[]), NewItemOutcome::Failed);
    }

    /// #2344: When the created item could not be identified despite `S_OK`, it is folded neither
    /// into a cancellation nor into a creation (kept apart from the `COPYENGINE_S_USER_IGNORED` of
    /// [Skip]. The caller returns the original error).
    #[test]
    fn new_item_outcome_s_ok_without_item_is_unconfirmed() {
        let v = [verdict(REQUIRES_ELEVATION, false), verdict(0, false)];
        assert_eq!(
            new_item_outcome(false, &v, &[]),
            NewItemOutcome::Unconfirmed
        );
    }

    /// #2344 (review P2 of PR#2371): The shell recreation returns **the name the shell actually
    /// gave**. When `NewItem` is called for an existing name in a writable place, the shell
    /// creates `dup (2)` without showing a confirmation (measurement N6). If the requested `dup`
    /// (someone else's existing item) were returned, Undo would delete it.
    #[test]
    fn create_with_shell_returns_the_name_the_shell_gave() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("dup")).unwrap();
        let outcome = create_with_shell(tmp.path(), "dup", NewItemKind::Dir, 0);
        assert_eq!(outcome, NewItemOutcome::Created("dup (2)".into()));
        assert!(tmp.path().join("dup (2)").is_dir());
    }

    /// #2344: It does not open an existing file. With `File::create` the contents would be
    /// truncated, and in a protected place the collision would turn into access denied and go to
    /// elevation.
    #[test]
    fn create_file_does_not_truncate_an_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"keep").unwrap();
        let r = create_file(tmp.path(), "a.txt", None);
        assert!(
            matches!(&r, Err(AppError::AlreadyExists(n)) if n == "a.txt"),
            "{r:?}"
        );
        assert_eq!(std::fs::read(tmp.path().join("a.txt")).unwrap(), b"keep");
    }

    /// The collation key for tests: the path as it is (`PairKey::of` touches the file system).
    fn plain_key(p: &Path) -> crate::infrastructure::local_filesystem::transfer::PairKey {
        use std::os::windows::ffi::OsStrExt;
        crate::infrastructure::local_filesystem::transfer::PairKey::from_long_form(
            p.as_os_str().encode_wide().collect(),
        )
    }

    /// The key of the queued side (in production it is made with `PairKey::of` before the rename).
    fn keys(paths: &[PathBuf]) -> Vec<crate::infrastructure::local_filesystem::transfer::PairKey> {
        paths.iter().map(|p| plain_key(p)).collect()
    }

    /// On the real file system (a temporary folder that needs no elevation), 3 items are renamed in
    /// one operation, and it works even when an abnormal name (trailing period) is mixed in.
    #[test]
    fn rename_batch_renames_all_in_one_operation() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let b = fixture::create_file(tmp.path(), "b.txt");
        // An abnormal name (cannot be addressed by the shell). An ordinary-named `dot` is placed
        // next to it to detect a mix-up.
        let dot = fixture::create_file(tmp.path(), "dot.");
        fixture::create_file(tmp.path(), "dot");

        let items = vec![
            (a.clone(), "a2.txt".to_string()),
            (b.clone(), "b2.txt".to_string()),
            (dot.clone(), "dot_fixed.txt".to_string()),
        ];
        let out = rename_batch(&items, RenameIntent::NewName, None, None, None);

        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0, 1, 2]);
        assert!(!fixture::exists(&a) && !fixture::exists(&b));
        assert!(fixture::exists(&tmp.path().join("a2.txt")));
        assert!(fixture::exists(&tmp.path().join("b2.txt")));
        assert!(fixture::exists(&tmp.path().join("dot_fixed.txt")));
        assert!(
            fixture::exists(&tmp.path().join("dot")),
            "the neighbor `dot` must not be dragged in"
        );
    }

    /// In a forward rename (`NewName`), only the item whose new name is an abnormal name fails, and
    /// the rest of the same batch is renamed (self-review low). The validation that **does not let
    /// abnormal names be created** is kept.
    #[test]
    fn rename_batch_fails_only_the_item_with_an_invalid_name() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let b = fixture::create_file(tmp.path(), "b.txt");
        let c = fixture::create_file(tmp.path(), "c.txt");
        let items = vec![
            (a.clone(), "a2.txt".to_string()),
            (b.clone(), "b.".to_string()),
            (c.clone(), "c2.txt".to_string()),
        ];
        let out = rename_batch(&items, RenameIntent::NewName, None, None, None);
        assert_eq!(out.renamed, vec![0, 2]);
        assert!(
            matches!(out.error, Some(AppError::InvalidFileName(_))),
            "the failure for the invalid name is returned: {:?}",
            out.error
        );
        assert!(
            fixture::exists(&b),
            "the item with the invalid name is not touched"
        );
        assert!(fixture::exists(&tmp.path().join("a2.txt")));
        assert!(fixture::exists(&tmp.path().join("c2.txt")));
    }

    /// #2366: The restore of Undo (`RestoreName`) can go back to an abnormal name that existed
    /// before the rename. The restore target (the ordinary name on the `x_restore` side) can be
    /// addressed by the shell, but the restore destination cannot, so it does not go through the
    /// shell — if it did, the trailing period would be dropped and it would turn into the neighbor
    /// `dot`. The test checks as a pair that the neighboring ordinary name (with contents) is
    /// intact, and that the restored name exists in its real spelling while the ordinary name is
    /// gone.
    #[test]
    fn rename_batch_restore_returns_to_an_abnormal_name() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        for (name, neighbour) in [("dot.", "dot"), ("space ", "space"), ("CON", "CON2")] {
            let tmp = tempfile::TempDir::new().expect("temp dir");
            let original = fixture::create_file(tmp.path(), name);
            let neighbour_path = tmp.path().join(neighbour);
            if neighbour != "CON2" {
                std::fs::write(&neighbour_path, b"neighbour").unwrap();
            }
            let fixed_name = format!("{name}_x");
            let fixed = tmp.path().join(&fixed_name);

            // Fix the abnormal name into an ordinary name (forward).
            let out = rename_batch(
                &[(original.clone(), fixed_name.clone())],
                RenameIntent::NewName,
                None,
                None,
                None,
            );
            assert!(out.error.is_none(), "{name:?}: {:?}", out.error);
            assert!(fixture::exists(&fixed), "{name:?}: the fixed name exists");
            assert!(
                !fixture::exists(&original),
                "{name:?}: the original abnormal name is gone"
            );

            // Undo: go back to the abnormal name.
            let out = rename_batch(
                &[(fixed.clone(), name.to_string())],
                RenameIntent::RestoreName,
                None,
                None,
                None,
            );
            assert!(out.error.is_none(), "{name:?}: {:?}", out.error);
            assert_eq!(out.renamed, vec![0]);
            assert!(
                fixture::real_names(tmp.path()).iter().any(|n| n == name),
                "{name:?}: restored in its real spelling: {:?}",
                fixture::real_names(tmp.path())
            );
            assert!(
                !fixture::exists(&fixed),
                "{name:?}: the ordinary name is gone"
            );
            if neighbour != "CON2" {
                assert_eq!(
                    std::fs::read(&neighbour_path).unwrap(),
                    b"neighbour",
                    "{name:?}: the neighboring ordinary name is not dragged in"
                );
            }
        }
    }

    /// #2366: The actual shape of a batch-rename Undo — items that go back to an ordinary name (shell
    /// route) and items that go back to an abnormal name (own route) are mixed in the same reverse
    /// plan. The own route runs first, so `renamed` is reordered into the order of items, and the
    /// actual destinations of both routes are complete.
    #[test]
    fn rename_batch_restore_mixes_shell_and_direct_items() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let plain = fixture::create_file(tmp.path(), "x.txt");
        let fixed = fixture::create_file(tmp.path(), "dot._x");

        let out = rename_batch(
            &[
                (plain.clone(), "a.txt".to_string()),
                (fixed.clone(), "dot.".to_string()),
            ],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.renamed, vec![0, 1]);
        assert_eq!(out.actual_paths.get(&0), Some(&tmp.path().join("a.txt")));
        assert_eq!(out.actual_paths.get(&1), Some(&tmp.path().join("dot.")));
        let names = fixture::real_names(tmp.path());
        assert!(
            names.iter().any(|n| n == "a.txt") && names.iter().any(|n| n == "dot."),
            "both exist in their real spelling: {names:?}"
        );
        assert!(!fixture::exists(&plain) && !fixture::exists(&fixed));
    }

    /// #2366: If the restore destination already exists, it does not overwrite and gives
    /// `AlreadyExists`. Both the existing contents and the restore target remain.
    #[test]
    fn rename_batch_restore_does_not_overwrite() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let existing = fixture::create_file(tmp.path(), "dot.");
        std::fs::write(win32_path::exact_path(&existing), b"existing").unwrap();
        let fixed = fixture::create_file(tmp.path(), "dot._x");

        let out = rename_batch(
            &[(fixed.clone(), "dot.".to_string())],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(
            matches!(out.error, Some(AppError::AlreadyExists(_))),
            "{:?}",
            out.error
        );
        assert!(out.renamed.is_empty());
        assert_eq!(
            std::fs::read(win32_path::exact_path(&existing)).unwrap(),
            b"existing",
            "the existing `dot.` is not overwritten"
        );
        assert!(fixture::exists(&fixed), "the restore target remains");
    }

    /// #2366: Even with `RestoreName` the syntax validation remains (a name that cannot exist is
    /// rejected).
    #[test]
    fn rename_batch_restore_still_rejects_invalid_syntax() {
        use crate::tests::abnormal_names as fixture;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = fixture::create_file(tmp.path(), "a.txt");
        let out = rename_batch(
            &[(a.clone(), "a?b".to_string())],
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(
            matches!(out.error, Some(AppError::InvalidFileName(_))),
            "{:?}",
            out.error
        );
        assert!(fixture::exists(&a));
    }

    /// Even when passed a path containing an 8.3 short name, an item that was renamed is not made
    /// "not renamed" (self-review high). If the collation key is made **after** the rename, the
    /// original path is gone, so it is lowercased in its short form and does not match the long
    /// form the shell returns. It cannot be measured on a volume that does not create short names,
    /// so it passes through there.
    #[test]
    fn rename_batch_counts_items_given_by_short_names_as_renamed() {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let dir = tmp.path().join("nf2346 long folder name");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let wide = to_wide(file.as_os_str());
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide` is null-terminated, and `buf` is lent only for the duration of the call.
        let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        assert!(n > 0 && n < buf.len(), "GetShortPathNameW");
        let short = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        if !short.to_string_lossy().contains('~') {
            eprintln!("a volume that does not create short names: {short:?}");
            return;
        }
        let out = rename_batch(
            &[(short.clone(), "a2.txt".to_string())],
            RenameIntent::NewName,
            None,
            None,
            None,
        );
        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0]);
        assert!(dir.join("a2.txt").exists());
        // The actual destination is answered in the caller's form (the parent of the short name)
        // (#2353). If it were answered in the shell's long form, the caller's matching (the Undo
        // record and tag following) would miss.
        assert_eq!(
            out.actual_paths.get(&0),
            Some(&short.parent().unwrap().join("a2.txt"))
        );
    }

    /// When renaming to an existing name, the shell gives another name with
    /// `FOF_RENAMEONCOLLISION`. That name is returned as the actual destination (#2353). If the
    /// planned `b.txt` were returned, Undo would rename **the other person's file that collided**
    /// (measurement: `a.txt`=OTHER and `b (2).txt`=MINE were left).
    #[test]
    fn rename_batch_reports_the_collision_renamed_destination() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        std::fs::write(&a, b"MINE").unwrap();
        std::fs::write(&b, b"OTHER").unwrap();

        let out = rename_batch(
            &[(a.clone(), "b.txt".to_string())],
            RenameIntent::NewName,
            None,
            None,
            None,
        );

        assert!(out.error.is_none(), "error: {:?}", out.error);
        assert_eq!(out.renamed, vec![0]);
        let actual = out
            .actual_paths
            .get(&0)
            .expect("the actual destination is required");
        assert_ne!(actual, &b, "the planned name is the other person's file");
        assert_eq!(actual.parent(), Some(tmp.path()));
        assert_eq!(std::fs::read(actual).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");
    }

    /// Looking up the actual name from the capture: it matches across case differences, takes the
    /// last capture of the same item, and does not return an item without a capture or a capture
    /// without a destination name (the caller regards them as the plan).
    #[test]
    fn rename_batch_actual_names_takes_the_last_capture_per_item() {
        let queued = keys(&[
            PathBuf::from(r"C:\d\a.txt"),
            PathBuf::from(r"C:\d\b.txt"),
            PathBuf::from(r"C:\d\c.txt"),
        ]);
        let captured = vec![
            (PathBuf::from(r"C:\D\A.TXT"), PathBuf::from(r"C:\d\x.txt")),
            (
                PathBuf::from(r"C:\d\a.txt"),
                PathBuf::from(r"C:\d\x (2).txt"),
            ),
            (PathBuf::from(r"C:\d\b.txt"), PathBuf::new()),
        ];
        let got = rename_batch_actual_names(&queued, &captured, plain_key);
        assert_eq!(got, vec![(0, std::ffi::OsString::from("x (2).txt"))]);
    }

    #[test]
    fn rename_batch_indices_folds_to_the_last_event_per_item() {
        let queued = vec![PathBuf::from("C:\\d\\a"), PathBuf::from("C:\\d\\b")];
        // a: Transferred after PENDING. b: stays PENDING with no result.
        let verdicts = vec![
            (
                PathBuf::from("C:\\d\\a"),
                PostItemVerdict::Pending,
                0x0027_000B,
            ),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Pending,
                0x0027_000B,
            ),
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, plain_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, None);
        assert!(
            any_not,
            "b has no result yet, so it is not counted as renamed"
        );
    }

    #[test]
    fn rename_batch_indices_does_not_count_skipped_as_renamed() {
        let queued = vec![
            PathBuf::from("C:\\d\\a"),
            PathBuf::from("C:\\d\\b"),
            PathBuf::from("C:\\d\\c"),
        ];
        let verdicts = vec![
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Skipped,
                0x0027_0005,
            ),
            (PathBuf::from("C:\\d\\c"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, plain_key);
        assert_eq!(renamed, vec![0, 2]);
        assert_eq!(failed, None);
        assert!(any_not);
    }

    #[test]
    fn rename_batch_indices_reports_the_first_failure_in_queue_order() {
        let queued = vec![
            PathBuf::from("C:\\d\\a"),
            PathBuf::from("C:\\d\\b"),
            PathBuf::from("C:\\d\\c"),
        ];
        // The arrival order is c → b, but the first in plan order is b.
        let verdicts = vec![
            (
                PathBuf::from("C:\\d\\c"),
                PostItemVerdict::Failed,
                0x8027_0001,
            ),
            (
                PathBuf::from("C:\\d\\b"),
                PostItemVerdict::Failed,
                0x8027_0002,
            ),
            (PathBuf::from("C:\\d\\a"), PostItemVerdict::Transferred, 0),
        ];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, plain_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, Some((1, 0x8027_0002)));
        assert!(any_not);
    }

    #[test]
    fn rename_batch_indices_matches_paths_regardless_of_case() {
        let queued = vec![PathBuf::from("C:\\Dir\\File.TXT")];
        let verdicts = vec![(
            PathBuf::from("c:\\dir\\file.txt"),
            PostItemVerdict::Transferred,
            0,
        )];
        let (renamed, failed, any_not) = rename_batch_indices(&keys(&queued), &verdicts, plain_key);
        assert_eq!(renamed, vec![0]);
        assert_eq!(failed, None);
        assert!(!any_not);
    }

    /// A deletion without elevation (#2368) runs nothing in the second pass, and an ordinary
    /// deletion runs the targets as they are. If `Never` returned the targets, the elevation
    /// confirmation would appear again in the rollback of a link replacement.
    #[test]
    fn elevation_retry_runs_only_when_offered() {
        let targets = vec![PathBuf::from("C:\\d\\a"), PathBuf::from("C:\\d\\b")];
        assert_eq!(
            elevation_retry_to_run(ElevationRetry::Offer, &targets),
            targets.as_slice()
        );
        assert!(elevation_retry_to_run(ElevationRetry::Never, &targets).is_empty());
    }

    #[test]
    fn elevation_retry_targets_only_access_denied_items() {
        use crate::infrastructure::local_filesystem::win32_error_codes::COPYENGINE_E_SHARING_VIOLATION_SRC;
        let a = PathBuf::from("C:\\d\\a");
        let b = PathBuf::from("C:\\d\\b");
        let c = PathBuf::from("C:\\d\\c");
        let gone = PathBuf::from("C:\\d\\gone");
        let ok = PathBuf::from("C:\\d\\ok");
        let denied = win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC;
        let verdicts = vec![
            (
                a.clone(),
                PostItemVerdict::Failed,
                COPYENGINE_E_SHARING_VIOLATION_SRC,
            ),
            (b.join("child.txt"), PostItemVerdict::Failed, denied),
            (c.clone(), PostItemVerdict::Transferred, 0),
            (gone.clone(), PostItemVerdict::Failed, denied),
            (ok.clone(), PostItemVerdict::Transferred, 0),
        ];
        let queued = vec![a, b.clone(), c, gone.clone(), ok];
        let targets = elevation_retry_targets(&queued, &verdicts, |p| p != gone, spelled_key);
        assert_eq!(
            targets,
            vec![b],
            "sharing violations, vanished items and successes are excluded; a denial only beneath is included"
        );
    }

    /// It does not miss even when the form of the input (case) differs from the long form on the
    /// outcome side, and it does not pick up across a component boundary (self-review M1). With a
    /// raw `starts_with`, the former makes the second pass silently not run.
    #[test]
    fn elevation_retry_targets_match_by_key_on_component_boundary() {
        let denied = win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC;
        let upper = PathBuf::from("C:\\NF1450\\Locked");
        let a = PathBuf::from("C:\\nf1450\\a");
        let verdicts = vec![
            (
                PathBuf::from("c:\\nf1450\\locked\\child.txt"),
                PostItemVerdict::Failed,
                denied,
            ),
            (
                PathBuf::from("c:\\nf1450\\ab\\x.txt"),
                PostItemVerdict::Failed,
                denied,
            ),
        ];
        let queued = vec![upper.clone(), a];
        let targets = elevation_retry_targets(&queued, &verdicts, |_| true, spelled_key);
        assert_eq!(
            targets,
            vec![upper],
            "a case difference is picked up, and `a` is not made beneath `ab`"
        );
    }

    /// The key of a path as it is spelled, without asking the file system (the test paths do not
    /// exist, and `PairKey::of` would fall back to the same spelling).
    fn spelled_key(path: &Path) -> crate::infrastructure::local_filesystem::transfer::PairKey {
        use std::os::windows::ffi::OsStrExt;
        crate::infrastructure::local_filesystem::transfer::PairKey::from_long_form(
            path.as_os_str().encode_wide().collect(),
        )
    }

    /// `a.txt` denied and `A.txt` in use in a case-sensitive folder: only `a.txt` enters the
    /// second pass (#3400). With the folded key alone, both did, and the shell asked about the
    /// file in use.
    #[test]
    fn elevation_retry_targets_take_only_the_denied_one_of_two_case_names() {
        use crate::infrastructure::local_filesystem::win32_error_codes::COPYENGINE_E_SHARING_VIOLATION_SRC;
        let lower = PathBuf::from("C:\\d\\a.txt");
        let upper = PathBuf::from("C:\\d\\A.txt");
        for (denied, in_use) in [(&lower, &upper), (&upper, &lower)] {
            let verdicts = vec![
                (
                    in_use.clone(),
                    PostItemVerdict::Failed,
                    COPYENGINE_E_SHARING_VIOLATION_SRC,
                ),
                (
                    denied.clone(),
                    PostItemVerdict::Failed,
                    win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC,
                ),
            ];
            let queued = vec![lower.clone(), upper.clone()];
            let targets = elevation_retry_targets(&queued, &verdicts, |_| true, spelled_key);
            assert_eq!(
                targets,
                vec![denied.clone()],
                "only the denied one: {denied:?}"
            );
        }
    }

    /// A denial inside one of two folders whose names differ only in case goes to that folder
    /// (#3400).
    #[test]
    fn elevation_retry_targets_take_the_folder_spelled_like_the_denied_child() {
        let lower = PathBuf::from("C:\\d\\sub");
        let upper = PathBuf::from("C:\\d\\Sub");
        let verdicts = vec![(
            PathBuf::from("C:\\d\\Sub\\x.txt"),
            PostItemVerdict::Failed,
            win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC,
        )];
        let queued = vec![lower, upper.clone()];
        let targets = elevation_retry_targets(&queued, &verdicts, |_| true, spelled_key);
        assert_eq!(targets, vec![upper]);
    }

    /// The folder above the two items was submitted in another case than the shell reports, so
    /// neither is spelled exactly like the outcome; the name still tells which one it is (#3400).
    #[test]
    fn elevation_retry_targets_find_the_owner_typed_in_another_case() {
        let lower = PathBuf::from("C:\\D\\a.txt");
        let upper = PathBuf::from("C:\\D\\A.txt");
        let verdicts = vec![(
            PathBuf::from("C:\\d\\A.txt"),
            PostItemVerdict::Failed,
            win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC,
        )];
        let queued = vec![lower, upper.clone()];
        let targets = elevation_retry_targets(&queued, &verdicts, |_| true, spelled_key);
        assert_eq!(targets, vec![upper]);
    }

    /// A nested selection (`Box` and `Box\inner`) leaves both with the denied child, so both are
    /// retried, as before #3400; the twin spelled `box` is not.
    #[test]
    fn elevation_retry_targets_keep_every_level_of_a_nested_selection() {
        let outer = PathBuf::from("C:\\d\\Box");
        let twin = PathBuf::from("C:\\d\\box");
        let inner = PathBuf::from("C:\\d\\Box\\inner");
        let verdicts = vec![(
            PathBuf::from("C:\\d\\Box\\inner\\x.txt"),
            PostItemVerdict::Failed,
            win32_error_codes::COPYENGINE_E_ACCESS_DENIED_SRC,
        )];
        let queued = vec![outer.clone(), twin, inner.clone()];
        let targets = elevation_retry_targets(&queued, &verdicts, |_| true, spelled_key);
        assert_eq!(targets, vec![outer, inner]);
    }

    #[test]
    fn elevated_retry_flags_drop_noerrorui_and_keep_mode() {
        for mode in [DeleteMode::Trash, DeleteMode::Permanent] {
            for ask in [false, true] {
                let f = elevated_retry_flags(mode, ask).0;
                assert_eq!(f & FOF_NOERRORUI.0, 0);
                assert_ne!(f & FOF_NOCONFIRMATION.0, 0);
                assert_ne!(f & FOF_SILENT.0, 0);
                assert_eq!(f & FOF_ALLOWUNDO.0 != 0, mode == DeleteMode::Trash);
                let first = delete_flags(mode, true, ask).0;
                assert_ne!(first & FOF_NOERRORUI.0, 0);
                assert_eq!(
                    first & !FOF_NOERRORUI.0,
                    f,
                    "the only difference from the first pass is NOERRORUI"
                );
            }
        }
    }

    /// An aborted operation without a failure outcome still checks the queued paths (#3048).
    ///
    /// That is how "Skip" on the shell's "delete permanently?" question ends. If the abort stopped
    /// counting, the folder the user kept would come back as `Ok` = "gone" (measured in
    /// `long_path_trash_probe_declining_by_click`, which CI does not run — this pins the decision).
    #[test]
    fn an_abort_without_a_failure_checks_the_queued_paths() {
        let queued = vec![PathBuf::from(r"C:\d\top"), PathBuf::from(r"C:\d\a.txt")];
        let unresolved = vec![PathBuf::from(r"C:\d\gone")];

        let both = {
            let mut v = unresolved.clone();
            v.extend(queued.iter().cloned());
            v
        };
        assert_eq!(
            miss_candidates(2, false, true, unresolved.clone(), &queued),
            MissCandidates::IfStillPresent(both.clone()),
            "abort alone"
        );
        assert_eq!(
            miss_candidates(2, true, false, unresolved.clone(), &queued),
            MissCandidates::IfStillPresent(both),
            "a failure outcome (#1348)"
        );
        assert_eq!(
            miss_candidates(2, false, false, unresolved.clone(), &queued),
            MissCandidates::IfStillPresent(unresolved.clone()),
            "a clean run looks only at what could not be queued"
        );
        assert_eq!(
            miss_candidates(0, false, true, unresolved.clone(), &queued),
            MissCandidates::Certain(unresolved),
            "nothing queued"
        );
    }

    /// A send to the Recycle Bin asks the shell before it turns into a permanent deletion (#3048).
    ///
    /// Without `FOF_WANTNUKEWARNING`, `FOF_NOCONFIRMATION` lets the shell destroy a folder whose
    /// descendants are too long for the Recycle Bin without a word (measured). A permanent delete
    /// must not carry it (the app already asked), and a request made only of items on locations
    /// without a Recycle Bin does not either — every item there would raise the question.
    #[test]
    fn trash_flags_ask_before_turning_permanent() {
        let types = |letter: char| match letter.to_ascii_lowercase() {
            'n' => crate::infrastructure::local_filesystem::DRIVE_REMOTE,
            _ => 3, // DRIVE_FIXED
        };
        let local = PathBuf::from(r"C:\dir\a");
        let remote = PathBuf::from(r"N:\dir\b");
        let unc = PathBuf::from(r"\\server\share\c");

        assert!(asks_before_permanent(
            DeleteMode::Trash,
            std::slice::from_ref(&local),
            types
        ));
        assert!(
            asks_before_permanent(DeleteMode::Trash, &[remote.clone(), local.clone()], types),
            "one local item is enough"
        );
        assert!(!asks_before_permanent(
            DeleteMode::Trash,
            &[remote, unc],
            types
        ));
        assert!(!asks_before_permanent(
            DeleteMode::Permanent,
            std::slice::from_ref(&local),
            types
        ));

        let nuke = |f: FILEOPERATION_FLAGS| f.0 & FOF_WANTNUKEWARNING.0 != 0;
        assert!(nuke(delete_flags(DeleteMode::Trash, true, true)));
        assert!(nuke(elevated_retry_flags(DeleteMode::Trash, true)));
        assert!(!nuke(delete_flags(DeleteMode::Trash, true, false)));
        assert!(!nuke(delete_flags(DeleteMode::Permanent, true, true)));
    }

    #[test]
    fn access_denied_residue_reports_items_not_deleted_access_denied() {
        let n = || "a".to_string();
        assert!(matches!(
            residue_error(n(), None, true),
            AppError::ItemsNotDeletedAccessDenied(_)
        ));
        assert!(matches!(
            residue_error(n(), Some("a: app".into()), true),
            AppError::ItemsNotDeletedInUse { .. }
        ));
        assert!(matches!(
            residue_error(n(), None, false),
            AppError::ItemsNotDeleted(_)
        ));
    }

    // The collation key of a synthetic (nonexistent) path becomes `PairKey::of`'s fallback
    // (lowercasing). The capture side also goes through the same one, so they match (the same
    // policy as the tests of transfer::build_outcomes).
    #[test]
    fn resolve_captured_pairs_top_level_with_trash() {
        let src_keys = vec![(
            PathBuf::from("C:\\a.txt"),
            crate::infrastructure::local_filesystem::transfer::PairKey::of(&PathBuf::from(
                "C:\\a.txt",
            )),
        )];
        let captured = vec![(
            PathBuf::from("C:\\a.txt"),
            PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
        )];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(deleted, vec![PathBuf::from("C:\\a.txt")]);
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].src, PathBuf::from("C:\\a.txt"));
        assert_eq!(
            trashed[0].trash,
            PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")
        );
    }

    /// What is reported as a miss is not "what could not be queued" but **"what still exists"**
    /// (reconciling the review finding P2 of PR#1721 with the existing contract
    /// `tests::test_delete_items_continues_after_nonexistent_path`).
    ///
    /// A shell deletion queues several items into one `IFileOperation`, so **if even one item
    /// could be queued, `PerformOperations()` succeeds**. Discarding the items that could not be
    /// queued would make "it was deleted yet remains" silent — but most of the reasons for failing
    /// to queue are that **the entity disappeared before the deletion**, and in that case the state
    /// the user wanted already holds. The only observation point that separates the two is "does it
    /// still exist".
    #[test]
    fn still_present_reports_only_what_survived() {
        use crate::tests::abnormal_names as fixture;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("temp dir");
        let alive = tmp.path().join("alive.txt");
        std::fs::write(&alive, b"x").expect("write");
        let ghost = tmp.path().join("ghost.txt"); // not created
        // It must answer "exists" even for an abnormal name (`Path::exists()` queries `dot.` as
        // `dot`).
        let odd = fixture::create_file(tmp.path(), "dot.");

        assert_eq!(
            still_present(vec![alive.clone(), ghost.clone(), odd.clone()]),
            vec![alive, odd],
            "a target that vanished is not reported (no modal every time for a race where the list and the entity merely drifted apart)"
        );
        assert!(still_present(vec![ghost]).is_empty());
    }

    #[test]
    fn resolve_captured_drops_uncaptured() {
        // If not even one event has arrived, it can be said neither that it was deleted nor that
        // there is material.
        let key = crate::infrastructure::local_filesystem::transfer::PairKey::of(&PathBuf::from(
            "C:\\a.txt",
        ));
        let src_keys = vec![(PathBuf::from("C:\\a.txt"), key)];
        let (deleted, trashed) = resolve_captured(&src_keys, &[], &[]);
        assert!(deleted.is_empty());
        assert!(trashed.is_empty());
    }

    /// What was deleted by the route that does not go through the shell (abnormal names) produces
    /// no capture, so it is carried separately (#1764).
    #[test]
    fn resolve_captured_includes_items_deleted_without_the_shell() {
        let odd = PathBuf::from("C:\\dot.");
        let (deleted, trashed) = resolve_captured(&[], &[], std::slice::from_ref(&odd));
        assert_eq!(deleted, vec![odd], "the identity can be named");
        assert!(
            trashed.is_empty(),
            "it is a route that cannot send to the Recycle Bin, so there is no material"
        );
    }

    /// **The `src` returned is the very path the caller passed** (#1764).
    ///
    /// The caller (`build_delete_record` / tag following) narrows the record by matching with
    /// `PathBuf` equality against the submitted path. `Path` equality compares components, so
    /// separators and a trailing separator make no difference, but **folding `..` does** — if the
    /// normalized form were returned, the match would miss there, and "it was deleted but the
    /// material cannot be named" = a reversible deletion would fall to not undoable. Only the check
    /// key needs to be made from the normalized form.
    #[test]
    fn resolve_captured_answers_in_the_callers_own_paths() {
        use crate::infrastructure::local_filesystem::transfer::PairKey;

        // The caller passes a form containing `..`, and the capture side (the shell) returns the
        // folded form.
        let requested = PathBuf::from("C:\\dir\\..\\a.txt");
        let normalized = crate::domain::virtual_path::normalize_path_buf(&requested);
        assert_ne!(
            requested, normalized,
            "premise: normalization changes the spelling"
        );

        let src_keys = vec![(requested.clone(), PairKey::of(&normalized))];
        let captured = vec![(normalized, PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"))];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![requested.clone()],
            "the identity also stays as the submitted path"
        );
        assert_eq!(trashed.len(), 1);
        assert_eq!(
            trashed[0].src, requested,
            "it is returned as the submitted path"
        );
    }

    /// A capture without a path in the Recycle Bin (permanent deletion, or a send to the Recycle
    /// Bin whose capture failed) is not made material.
    ///
    /// **What is dropped is "what has no material", not "what was not deleted"** (#1764). In a
    /// permanent deletion no `psinewlycreated` arrives, so the second element is empty, but the
    /// entity is gone — so it goes into the identity. If the two were merged here, the results of a
    /// permanent deletion would vanish entirely.
    #[test]
    fn resolve_captured_keeps_identity_for_captures_without_a_trash_path() {
        let key = crate::infrastructure::local_filesystem::transfer::PairKey::of(&PathBuf::from(
            "C:\\a.txt",
        ));
        let src_keys = vec![(PathBuf::from("C:\\a.txt"), key)];
        let captured = vec![(PathBuf::from("C:\\a.txt"), PathBuf::new())];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\a.txt")],
            "it can be said to be deleted even without material"
        );
        assert!(
            trashed.is_empty(),
            "it does not become a key for restoration"
        );
    }

    #[test]
    fn resolve_captured_ignores_descendants() {
        // The Post events of items beneath do not match the top-level src, so they are excluded.
        let key = crate::infrastructure::local_filesystem::transfer::PairKey::of(&PathBuf::from(
            "C:\\dir",
        ));
        let src_keys = vec![(PathBuf::from("C:\\dir"), key)];
        let captured = vec![
            (
                PathBuf::from("C:\\dir"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1"),
            ),
            (
                PathBuf::from("C:\\dir\\child.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1\\child.txt"),
            ),
        ];
        let (deleted, trashed) = resolve_captured(&src_keys, &captured, &[]);
        assert_eq!(
            deleted,
            vec![PathBuf::from("C:\\dir")],
            "items beneath are not counted as results"
        );
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].trash, PathBuf::from("C:\\$Recycle.Bin\\x\\$R1"));
    }

    /// The index is built once and then looked up, so each element of captured is keyed **only
    /// once** (#2042). The old implementation (a `find` over n src_keys × n captured) would make n²
    /// calls, so if it stayed that way this would fail with `calls == 64`.
    #[test]
    fn resolve_captured_keys_each_capture_once() {
        use crate::infrastructure::local_filesystem::transfer::PairKey;

        let n = 64usize;
        let src_keys: DeleteSrcKeys = (0..n)
            .map(|i| {
                let path = PathBuf::from(format!("C:\\a{i}.txt"));
                let key = PairKey::of(&path);
                (path, key)
            })
            .collect();
        let captured: Vec<(PathBuf, PathBuf)> = (0..n)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\a{i}.txt")),
                    PathBuf::from(format!("C:\\$Recycle.Bin\\x\\$R{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            PairKey::of(p)
        };
        let (deleted, trashed) = resolve_captured_keyed(&src_keys, &captured, &[], counting_key);

        assert_eq!(
            calls.get(),
            n,
            "each element of captured must be keyed only once (not n²)"
        );
        assert_eq!(deleted.len(), n);
        assert_eq!(trashed.len(), n);
    }
}
