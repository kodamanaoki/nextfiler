use crate::domain::archive_format::CompressOptions;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    CompressibleFileSystem, DeleteOutcome, FileItem, FileSystem, ListingSink, NativeCopyOutcome,
    ProgressInfo, ResourceKey, RestoreOutcome, ShellActionFileSystem, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::watcher::{DirectoryWatch, FsEvent, WatchableFileSystem};
use crate::infrastructure::code_page;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

pub mod acl;
pub mod archive;
pub mod archive_source;
pub mod crud;
// A live check that actually measures, per route, writing to a place that only an administrator can
// write to (`#[ignore]`, not run in CI; #1450).
#[cfg(test)]
mod elevation_probe;
// A live check that measures on a real machine the resuming of writes when the extraction
// destination is a NAS (`#[ignore]`, not run in CI; #2081).
#[cfg(test)]
mod extract_nas_probe;
pub mod extract_output;
pub mod fat_limit;
pub mod link;
// A live check that measures where a send to the Recycle Bin silently turns into a permanent
// deletion because of path length (`#[ignore]`, not run in CI; #3048).
#[cfg(test)]
mod long_path_trash_probe;
mod ntfs_attributes;
pub mod progress_sink;
pub mod query;
pub mod resource_key;
pub mod shell_action;
// A live check that actually runs and measures the `delete` verb of the Recycle Bin (`#[ignore]`,
// not run in CI; #1765).
#[cfg(test)]
mod shell_action_delete_probe;
mod sparse;
pub mod total_bytes;
pub mod transfer;
mod unbuffered_read;
// A live check that actually measures how far `IFileOperation` reports the success or failure of
// each item (`#[ignore]`, not run in CI; #1904).
#[cfg(test)]
mod transfer_outcome_probe;
pub mod validation;
pub mod win32_error_codes;
pub mod write_denied;

/// Reduces a list of paths to a list of names for error display (#1706 / #1720).
///
/// The formatting with a limit is made only by [`crate::domain::error::summarize_names`]. This
/// function itself is also used by both delete ([`crud`]) and transfer ([`transfer`]), so it is
/// gathered into one — if it were kept in two places, the same selection would look different
/// when only one of them changed the limit or how names are taken.
pub(crate) fn display_names(paths: &[PathBuf]) -> String {
    crate::domain::error::summarize_names(paths.iter().map(|p| {
        p.file_name()
            .unwrap_or(p.as_os_str())
            .to_string_lossy()
            .into_owned()
    }))
}

#[cfg(test)]
#[path = "local_filesystem/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "local_filesystem/reparse_point_tests.rs"]
mod reparse_point_tests;

#[cfg(test)]
#[path = "local_filesystem/acl_tests.rs"]
mod acl_tests;

#[cfg(test)]
#[path = "local_filesystem/long_path_tests.rs"]
mod long_path_tests;

#[cfg(test)]
#[path = "local_filesystem/abnormal_name_tests.rs"]
mod abnormal_name_tests;

#[cfg(test)]
#[path = "local_filesystem/case_variant_tests.rs"]
mod case_variant_tests;

#[cfg(test)]
#[path = "local_filesystem/same_name_tests.rs"]
mod same_name_tests;

#[cfg(test)]
#[path = "local_filesystem/other_kind_tests.rs"]
mod other_kind_tests;

#[cfg(test)]
#[path = "local_filesystem/sparse_tests.rs"]
mod sparse_tests;

pub struct LocalFileSystem {
    /// The decision point for the code page that decodes ZIP entry names without the UTF-8 flag
    /// (the setting `zip_filename_encoding` + a per-archive override). Used by the extract command
    /// (#1283 / #1502).
    ///
    /// It holds **the same `Arc`** as the one handed to the browsing side (`ZipArchiveProvider`).
    /// If it were handed to only one of them, the names in the listing and the extracted file
    /// names would disagree for the same archive.
    zip_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
}

/// Rejects a write path that may not point where it reads (#3211).
///
/// `open_write` is given one composed path, so it cannot check "directly under the parent"; what
/// it can see is the two spellings by which a name taken from a source escapes the destination:
///
/// - **a `..` segment** — `dest\x\..\..\escaped.txt` is normalized before `File::create`, so it
///   lands two levels above `dest`;
/// - **a drive-relative path** (`C:name`) — what `Path::join` leaves when the joined name carried a
///   drive (`dest.join("C:name")`), resolved against the current directory of that drive.
///
/// The transfer rejects such names before they are joined (`check_transfer_child_name`); this is
/// the second line, for a caller that does not.
fn ensure_contained_write_path(path: &Path) -> Result<(), AppError> {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    if let Some(Component::Prefix(prefix)) = components.next()
        && matches!(prefix.kind(), Prefix::Disk(_))
        && !matches!(components.next(), Some(Component::RootDir))
    {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-name-forbidden-chars",
            vec![("name", path.to_string_lossy().into_owned())],
        )));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(AppError::InvalidPath(ErrorDetail::key_with(
            "error-detail-name-dots",
            vec![("name", "..".to_string())],
        )));
    }
    Ok(())
}

impl Default for LocalFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalFileSystem {
    /// Constructs without settings. ZIP entry names are treated as UTF-8.
    ///
    /// This is the same backward-compatible fallback as the browsing side's
    /// [`ZipArchiveProvider::default`](crate::infrastructure::zip_provider::ZipArchiveProvider),
    /// and a ZIP made up only of ASCII / UTF-8 file names can be extracted with it without
    /// trouble. Only the app itself (`main.rs`) reflects the settings, so it uses
    /// [`Self::with_zip_encoding`].
    pub fn new() -> Self {
        Self::with_zip_code_page(code_page::CP_UTF8)
    }

    /// Constructs using the app-wide [`ArchiveEncoding`] for decoding ZIP entry names (#1502).
    ///
    /// [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
    pub fn with_zip_encoding(
        zip_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    ) -> Self {
        LocalFileSystem { zip_encoding }
    }

    /// Constructs with a fixed code page (a shortcut for tests). It has no per-archive override.
    pub fn with_zip_code_page(zip_code_page: u32) -> Self {
        Self::with_zip_encoding(Arc::new(
            crate::application::archive_encoding::ArchiveEncoding::new(zip_code_page),
        ))
    }
}

/// The body of [`LocalFileSystem::get_display_name`]. How to look up the name of a known folder is
/// received as `known_folder` because the table is decided by the language of the real machine
/// (empty in an English environment) — so that, with a fake table, "for a known folder, the name
/// in the table wins" can be asserted regardless of the environment (#2320).
fn display_name_of(
    path: &Path,
    known_folder: impl FnOnce(&Path) -> Option<String>,
) -> Option<String> {
    if let Some(name) = known_folder(path) {
        Some(name)
    } else if let Some(name) = path.file_name() {
        Some(name.to_string_lossy().to_string())
    } else if let Some(distro) = crate::domain::virtual_path::wsl_distro_name(path) {
        // The share root of WSL (`\\wsl.localhost\Ubuntu`) has a file_name() of None, so with the
        // branch below the raw UNC string would become the tab name. Show the distribution name
        // (#658).
        Some(distro)
    } else if path.is_absolute() {
        // For a path like C:\, return the name without the trailing \ (C:), or return it as is
        let s = path.to_string_lossy().to_string();
        if s.ends_with('\\') && s.len() > 1 {
            Some(s[..s.len() - 1].to_string())
        } else {
            Some(s)
        }
    } else {
        None
    }
}

impl FileSystem for LocalFileSystem {
    /// The local boundary path is the physical path as it is (#2714).
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        Some(VirtualPath::Physical(path.to_path_buf()))
    }

    /// The case-sensitivity attribute of the folder itself, or the WSL / network rule (#3386).
    fn name_equivalence_in(
        &self,
        dir: &Path,
        names: &[&str],
    ) -> crate::domain::file_system::NameEquivalence {
        query::directory_name_equivalence(dir, names)
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        query::list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        query::exists(path)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        query::try_exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        query::list_drives()
    }

    fn is_drive_ready(&self, root: &str) -> bool {
        query::drive_root_ready(root)
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        query::get_item(path)
    }

    /// A local `Symlink` is a link that is not a folder: a link to a folder (a directory symbolic
    /// link, a junction) carries `FILE_ATTRIBUTE_DIRECTORY` and is classified as `Directory`. As a
    /// location it is therefore a file (PR#3169 review), so a launch argument naming a file
    /// symbolic link opens its parent with the link selected — what the plain launch does, whose
    /// `is_dir` does not pass a file link (`ShowItems`). `get_item` keeps `Symlink`, which the
    /// scans and copies rely on not to follow the link.
    fn location_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let mut item = query::get_item(path)?;
        if item.file_type == crate::domain::file_system::FileType::Symlink {
            item.file_type = crate::domain::file_system::FileType::File;
        }
        Ok(item)
    }

    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        query::real_case_path(path)
    }

    /// The display name (tab name, etc.). A known folder (Downloads, etc.) returns the same
    /// localized name as Explorer, only for the folder itself (#2320; what is consulted is a table
    /// built just once after startup, and no I/O happens here). **For display only** — a route
    /// that uses the name for identity, such as rename or comparison, must look at `file_name()`.
    /// The scope is the tab name that uses this name (and what derives from it, such as a closed
    /// tab). The breadcrumb segments and the flyout consult the same table
    /// (`known_folder_names::localized_name`) directly (#2429). The rows of the tree and the list
    /// keep the real folder name.
    fn get_display_name(&self, path: &Path) -> Option<String> {
        display_name_of(
            path,
            crate::infrastructure::known_folder_names::localized_name,
        )
    }

    /// The target is a real item obtained from the listing, so it goes through the same entry
    /// point as the other per-item operations (#1727 / #1728). If passed to `std::fs` in its
    /// ordinary form, `dot.` opens the neighbor `dot` — **it is not an error and the contents of
    /// the neighbor can be read**, so a copy across file systems would write the neighbor's data
    /// to the destination, and file verification would display the neighbor's hash next to the
    /// signature of this item (review P2 of PR#1738).
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let file = std::fs::File::open(crud::resolved_item_path(path)).map_err(AppError::Io)?;
        Ok(Box::new(file))
    }

    /// Reads bypassing the cache (#1387; see [`unbuffered_read`]). The path is resolved through the
    /// same entry point as [`open_read`](Self::open_read) — so that an abnormal name does not read
    /// the neighbor.
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        unbuffered_read::open(&crud::resolved_item_path(path)).map_err(AppError::Io)
    }

    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        query::file_identity(path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn fetched_copy_zone(&self, path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        // Just as a copy carries the original ADS, the file's own mark is carried over as it is
        // (#2896). The local file system is opened directly by the shell, so it never comes to
        // the fetch for opening, but the streaming copy reads it (#3213): a local file copied out
        // of search results or a tag view goes through `copy_one_item`, and the default Internet
        // would put a false mark on it.
        //
        // `read_as_origin`, not `read` (PR#3237 review): `read` folds every failure (a sharing
        // violation, access denied) into `None`, so a mark that merely cannot be read right now
        // would be dropped. `None` here means only "confirmed unmarked".
        crate::infrastructure::zone_identifier::read_as_origin(path)
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        Some(self)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        Some(self)
    }

    fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> {
        Some(self)
    }

    fn resource_key(&self, path: &Path) -> Option<ResourceKey> {
        Some(resource_key::local_resource_key(path))
    }
}

impl WatchableFileSystem for LocalFileSystem {
    /// Starts non-recursive watching of a local folder with `ReadDirectoryChangesW`
    /// ([`DirectoryWatcher`]) and returns the running handle as a [`DirectoryWatch`] (#693).
    ///
    /// Opening the watch handle is done on the worker thread, so **the calling thread does not
    /// touch the file system (#1214)**. Even when the handle cannot be opened (a path with no real
    /// entity, no access), `Ok` is returned here, and the failure appears as `wait_until_armed()`
    /// returning `false` (and no events arriving). After that, the worker retries the open and
    /// recovers by itself from a temporary failure. `Err` (mapped to [`AppError::Io`]) is only for
    /// the failure to create the thread/event (resource exhaustion).
    ///
    /// [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        let watcher = crate::infrastructure::directory_watcher::DirectoryWatcher::new(
            path, on_change, events, debounce, false,
        )
        .map_err(|e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-watch-failed",
                    vec![
                        ("path", path.display().to_string()),
                        ("message", e.to_string()),
                    ],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
        Ok(Box::new(watcher))
    }

    /// Starts recursive watching of a local folder with `ReadDirectoryChangesW`
    /// (`bWatchSubtree=TRUE`, [`DirectoryWatcher`]) (#2250 M1). The contract and how a failure
    /// appears are the same as [`watch`](Self::watch); the only difference is that it is set up
    /// with `subtree=true`.
    ///
    /// [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
    fn watch_subtree(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        let watcher = crate::infrastructure::directory_watcher::DirectoryWatcher::new(
            path, on_change, events, debounce, true,
        )
        .map_err(|e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-watch-failed",
                    vec![
                        ("path", path.display().to_string()),
                        ("message", e.to_string()),
                    ],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
        Ok(Box::new(watcher))
    }
}

impl ShellActionFileSystem for LocalFileSystem {
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::execute(path, window)
    }

    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::edit(path, window)
    }

    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::show_properties(path, window)
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        shell_action::restore_items(paths, window)
    }

    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        shell_action::restore_all_items(window)
    }

    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        shell_action::empty_recycle_bin(window)
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // Like restore, it is pure path-based processing, shared with `ShellFileSystem` (#1600).
        shell_action::delete_recycle_bin_items(paths, window)
    }
}

/// The value for a removable drive that `GetDriveTypeW` returns (the public ABI of `winbase.h`;
/// the constant of the windows crate is under a different feature, so it is placed here, as
/// `network_path` does).
const DRIVE_REMOVABLE: u32 = 2;
/// The value for a network drive that `GetDriveTypeW` returns.
const DRIVE_REMOTE: u32 = 4;

/// Classification of where a path sits (the pure part of `supports_virtual_trash`).
#[derive(Debug, PartialEq, Eq)]
enum PathLocation {
    /// `\\server\share` / `//server/share` / `\\?\UNC\server\share`.
    Unc,
    /// A path that starts with a drive letter (`C:\` / `\\?\C:\`).
    Drive(char),
    /// A relative path, a shell parsing name, and so on. It cannot be decided.
    Other,
}

fn classify_location(text: &str) -> PathLocation {
    if let Some(rest) = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix(r"\\.\"))
    {
        // `\\?\UNC\server\share` is the extended notation of UNC. `\\?\C:\...` is a local drive.
        if rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("UNC\\"))
        {
            return PathLocation::Unc;
        }
        return classify_drive(rest);
    }
    if text.starts_with(r"\\") || text.starts_with("//") {
        return PathLocation::Unc;
    }
    classify_drive(text)
}

fn classify_drive(text: &str) -> PathLocation {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        PathLocation::Drive(bytes[0] as char)
    } else {
        PathLocation::Other
    }
}

/// Whether it is a place where the shell's Recycle Bin cannot be used. Only the retrieval of the
/// drive type is split out as a parameter, so the rule itself can be measured even though CI has
/// no network / removable drive.
fn location_lacks_recycle_bin(text: &str, drive_type: impl Fn(char) -> u32) -> bool {
    match classify_location(text) {
        PathLocation::Unc => true,
        PathLocation::Drive(letter) => matches!(drive_type(letter), DRIVE_REMOTE | DRIVE_REMOVABLE),
        PathLocation::Other => false,
    }
}

/// The drive type of `letter:\` (`GetDriveTypeW`).
fn drive_type(letter: char) -> u32 {
    let root = windows::core::HSTRING::from(format!("{letter}:\\"));
    // SAFETY: `root` is null-terminated UTF-16. `GetDriveTypeW` only looks up the mount
    // information, returns a type value even on failure, and shows no dialog even for a drive that
    // is not attached.
    unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(&root) }
}

/// The rule of [`WritableFileSystem::can_move_to_trash`] with the drive-type lookup as a parameter
/// (the same split as [`location_lacks_recycle_bin`]).
///
/// - A name the shell cannot address never goes to the Recycle Bin (#1706).
/// - A path of `MAX_PATH` or more would be **deleted permanently** by the shell without a word
///   (#3048, measured in `long_path_trash_probe`). On a location that has no Recycle Bin anyway
///   the answer stays `true`: the delete job sets those items aside in the Virtual Trash (#1434),
///   which moves them instead of handing them to the Recycle Bin, so refusing them here would take
///   away the one route that keeps them restorable.
fn can_move_to_trash_with(path: &Path, drive_type: impl Fn(char) -> u32) -> bool {
    if crate::infrastructure::win32_path::has_shell_unaddressable_component(path) {
        return false;
    }
    !crate::infrastructure::win32_path::exceeds_recycle_bin_path_limit(path)
        || location_lacks_recycle_bin(&path.to_string_lossy(), drive_type)
}

impl WritableFileSystem for LocalFileSystem {
    fn settles_same_names(&self) -> bool {
        true
    }

    fn check_fits(&self, dest_dir: &Path, name: &str, len: u64) -> Result<(), AppError> {
        fat_limit::check_fits(dest_dir, name, Some(len))
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        // It is a direct write, so it cannot be elevated. An access denial goes to the dedicated
        // wording (#2343).
        crud::set_attributes(path, attributes).map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        crud::set_attributes_masked(path, attributes, mask)
            .map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        // Returns as it is the path that `crud::create_dir` actually created (normalized). If it
        // were returned as a drive-relative path (`X:new`), it would propagate as the parent path
        // of child items in a cross-file-system copy, and break by writing to a path that lacks
        // the separator (#958).
        //
        // The join is `Path::join`, not `join_child` (#1855). This is always an OS path, so the OS
        // separator is correct, and **only this can keep a drive-relative path** — `join_child`
        // sees `X:` as `is_absolute()` false and adds `/`, so `X:new` (relative to the current
        // directory of X) turns into a different place, `X:/new` (the absolute path of X).
        // For an access denial, if there is an owner, it is recreated with the shell's elevation
        // (#2344). An access denial that still remains goes to the dedicated wording (#2343).
        //
        // **The name must stay directly under the parent** (#3211). `Path::join` with `..\x`
        // climbs out and with `C:x` replaces the whole path, and `crud::create_dir` normalizes
        // what it is given. The transfer checks the names it takes from a source before they get
        // here; this is the second line for any caller that does not.
        crate::domain::fs_boundary_path::check_plain_child_name(name)?;
        let child = parent_path.join(name);
        crud::create_dir(&child, owner).map_err(|e| write_denied::admin_required_or(e, &child))
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        // Same as `create_dir_impl` (#2344 / #2343), including the name check (#3211).
        crate::domain::fs_boundary_path::check_plain_child_name(base_name)?;
        crud::create_file(parent_path, base_name, owner)
            .map_err(|e| write_denied::admin_required_or(e, parent_path))
    }

    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        rename_with_logging(target, new_name, owner)
    }

    fn rename_without_elevation(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        // Going through the shell (`IFileOperation`) shows a confirmation and UAC in a protected
        // location, so it renames with the direct API (`MoveFileExW`) (#2347).
        crud::rename_without_shell(target, new_name).inspect_err(|e| {
            log::error!(
                "LocalFileSystem::rename_without_elevation: target={target:?}, new_name={new_name}: {e}"
            );
        })
    }

    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        intent: crate::domain::file_system::RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> crate::domain::file_system::RenameBatchOutcome {
        log::info!("LocalFileSystem::rename_batch: {} items", items.len());
        let outcome = crud::rename_batch(items, intent, owner, cancel, progress);
        match &outcome.error {
            None => log::info!("LocalFileSystem::rename_batch: Success"),
            Some(e) => log::error!(
                "LocalFileSystem::rename_batch: Failed after {} renamed - {}",
                outcome.renamed.len(),
                e
            ),
        }
        outcome
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        // The local file system can derive the real name from paths with file_name(), so names is
        // not used (#467)
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let (outcome, result) =
            delete_items_with_logging(paths, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// Returns the results for what could be deleted even on failure (#1764). The job layer calls
    /// this one — `delete_items` discards the results with `Err`, so on a miss or a cancel midway
    /// **the items that were actually deleted** do not get into the history. The body is this one
    /// function, and `delete_items` is the thinner wrapper.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        delete_items_with_logging(paths, owner, progress_callback, cancellation_token)
    }

    /// It deletes with `FOF_ALLOWUNDO` removed, so permanent deletion can be guaranteed (#862).
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// In a place where the Recycle Bin cannot be used (UNC, a network drive, removable), a normal
    /// delete would become permanent, so the item is set aside in the Virtual Trash (#1434). A
    /// fixed disk uses the shell's Recycle Bin.
    fn supports_virtual_trash(&self, path: &Path) -> bool {
        location_lacks_recycle_bin(&path.to_string_lossy(), drive_type)
    }

    /// A move across volumes is done by the shell as a copy plus a delete (#2621). The decision is
    /// [`move_rewrites_data`] (resolved per item; the reason is in that function).
    fn native_move_rewrites_data(&self, srcs: &[PathBuf], dest: &Path) -> bool {
        move_rewrites_data(srcs, dest, &acl::volume_identity_of)
    }

    /// `crud::create_file` opens with `create_new`, so if one already exists it stops with
    /// `AlreadyExists` (#1391).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// Sending to the Recycle Bin goes through `IFileOperation` = the shell, so an item whose name
    /// the shell cannot address cannot be sent (#1706), and neither can one whose path is too long
    /// for the Recycle Bin (#3048). The decision does not touch the disk; the drive type is looked
    /// up only for a path that is too long.
    fn can_move_to_trash(&self, path: &Path) -> bool {
        can_move_to_trash_with(path, drive_type)
    }

    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        // The local file system can derive the real name from paths with file_name(), so names is
        // not used (#467)
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        delete_items_permanently_with_logging(paths, owner, progress_callback, cancellation_token).1
    }

    /// The "return the results even on failure" version of permanent deletion (#1764). The default
    /// merely delegates to `delete_items_permanently`, so this is overridden so that this side,
    /// which removes `FOF_ALLOWUNDO`, can also return **partial results**.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        delete_items_permanently_with_logging(paths, owner, progress_callback, cancellation_token)
    }

    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        // Permanent deletion that does not perform the second pass (the retry with elevation;
        // #1450) (#2368).
        crud::delete_items_permanently_without_elevation(paths).inspect_err(|e| {
            log::error!(
                "LocalFileSystem::delete_permanently_without_elevation: paths={paths:?}: {e}"
            );
        })
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        // The choice of overwrite itself is made by Win32 IFileOperation with its own conflict UI,
        // so the delegate is not used. Instead it reads "whether pre-approved before execution"
        // (#940) and "the default behavior of unattended mode" (#1448), reduces them to
        // `ConflictHandling`, and translates that into the shell's flags (if the confirmation UI
        // were shown when pre-approved or unattended, a dialog with nobody to respond would wait
        // forever).
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let (outcome, result) = copy_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
            false,
        );
        result.map(|()| outcome.dests)
    }

    /// Returns the results of what was already transferred even on failure (#1720). The job layer
    /// calls this one — `copy_items` discards the results with `Err`, so on a miss or a cancel
    /// midway **the items that were actually transferred** do not get into the history. The body
    /// is this one function, and `copy_items` is the thinner wrapper.
    ///
    /// The timestamps of recreated folders (#1854) are not included. A shell transfer cannot be
    /// peeked at midway, and it is the OS that creates the containers, so the job layer writes
    /// them back from the relative segment sequence it took **before** the transfer (this works
    /// because it is a file system where a composed path can point at the destination as it is).
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        copy_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
            collect_verify_pairs,
        )
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let (outcome, result) = move_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
        );
        result.map(|()| outcome.dests)
    }

    /// Returns the results of what was already transferred even on failure (#1720). The intent is
    /// the same as [`copy_items_partial`].
    ///
    /// [`copy_items_partial`]: crate::domain::file_system::WritableFileSystem::copy_items_partial
    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        move_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
        )
    }

    /// DACL adjustment after a transfer (#1583). The body is in [`acl`].
    ///
    /// Only the local file system overrides this — because only here are there access rights. If
    /// it stayed on the default implementation (which does nothing), the setting would be silently
    /// ignored even when enabled for cloud / connection file systems.
    fn adjust_transfer_acl(
        &self,
        dests: &[TransferDest],
        action: &crate::domain::acl::AclAction,
    ) -> (Vec<crate::domain::acl::AclSnapshot>, Result<(), AppError>) {
        acl::adjust_transfer_acl(dests, action)
    }

    fn capture_transfer_acl(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        copies: bool,
    ) -> crate::domain::acl::AclCarry {
        acl::capture_transfer_acl(srcs, dest, copies)
    }

    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        crud::remove_empty_dir(path).map(|()| crate::domain::file_system::EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    fn duplicate_item(
        &self,
        src: &Path,
        // The path is hierarchical, so the duplicate destination is derived from `src.parent()`
        // (`dest_dir` is not needed).
        _dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        transfer::duplicate_item(src, new_name, owner, cancellation_token)
    }

    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        // It is a direct write, so it cannot be elevated. An access denial goes to the dedicated
        // wording (#2343).
        crud::update_timestamps(path, created, modified, accessed, owner)
            .map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // The local file system can set all 3 kinds, created/modified/accessed, with SetFileTime
        // (#939).
        crate::domain::file_system::TimestampSupport::All
    }

    fn supports_attribute_change(&self) -> bool {
        // Only the local file system can change attributes with SetFileAttributes (#939).
        true
    }

    fn supports_zone_identifier_removal(&self) -> bool {
        // Only the local file system can have a Zone.Identifier (ADS) (#1373).
        true
    }

    fn remove_zone_identifier(&self, path: &Path) -> Result<bool, AppError> {
        crud::remove_zone_identifier(path)
    }

    fn write_zone_identifier(
        &self,
        path: &Path,
        zone: crate::domain::zone_identifier::ZoneId,
    ) -> Result<(), AppError> {
        crud::write_zone_identifier(path, zone)
    }

    fn supports_link_creation(&self) -> bool {
        true
    }

    fn create_link(
        &self,
        dest_dir: &Path,
        name: &str,
        target: &Path,
        kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        // It is a direct write, so it cannot be elevated. An access denial goes to the dedicated
        // wording (#2343).
        link::create_link(dest_dir, name, target, kind)
            .map_err(|e| write_denied::admin_required_or(e, &dest_dir.join(name)))
    }

    fn read_timestamps(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::FileTimestamps, AppError> {
        crud::read_timestamps(path)
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        _progress_callback: Option<std::sync::Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // Create a new file or truncate existing
        // Go through the same entry point as the reading side (`open_read`) (#1727 / #1728). In
        // the ordinary form, when the destination is `dot.` it **truncates the neighbor `dot` and
        // writes to it** — the place written to is different, so the transfer looks successful
        // while one of the user's files is destroyed.
        ensure_contained_write_path(path)?;
        // A file the FAT family cannot hold is refused before the first byte, and before an
        // existing file is truncated (#3375). Only the volume is asked of the parent, so the
        // ordinary form of the path is enough.
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            fat_limit::check_fits(dir, &name.to_string_lossy(), size_hint)?;
        }
        let resolved = crud::resolved_item_path(path);
        let file = std::fs::File::create(&resolved).map_err(|e| {
            // If it can be named as in use, a dedicated type (#1348). The remaining access denial
            // goes to the dedicated wording (#2343). What is named is `path` — `resolved` has the
            // `\\?\` form and would appear in the wording as it is (measurement).
            let code = e.raw_os_error().map(|c| c as u32);
            crud::in_use_error(code, &resolved)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path))
        })?;
        Ok(Box::new(file))
    }

    fn open_overwrite_existing(
        &self,
        path: &Path,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // `File::create` is CREATE_ALWAYS, which gives an access denial for a file with the hidden
        // attribute and erases the attributes even when it succeeds. This one is TRUNCATE_EXISTING
        // (no create), so it keeps the attributes, ACL, creation time and alternate data streams,
        // and a path that does not exist fails without being created (#1369). The entry point is
        // the same as `open_write`.
        let resolved = crud::resolved_item_path(path);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&resolved)
            .map_err(|e| {
                let code = e.raw_os_error().map(|c| c as u32);
                crud::in_use_error(code, &resolved)
                    .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path))
            })?;
        Ok(Box::new(file))
    }
}

impl CompressibleFileSystem for LocalFileSystem {
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        archive::compress_items(
            srcs,
            dest,
            options,
            owner,
            progress_callback,
            cancellation_token,
        )
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        password_source: crate::domain::file_system::PasswordSource<'_>,
        options: crate::domain::archive_format::ExtractOptions,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        archive::extract_items(
            src,
            dest,
            owner,
            // The per-archive override (#1502) takes effect for extraction as well. The browsing
            // side consults the same `ArchiveEncoding` with the same `src`, so the names that
            // appeared in the listing are written out as they are.
            self.zip_encoding.code_page_for(src),
            password_source,
            options,
            progress_callback,
            cancellation_token,
        )
    }
}

// Wrapper functions that involve logging
fn rename_with_logging(
    target: &Path,
    new_name: &str,
    owner: Option<isize>,
) -> Result<(), AppError> {
    log::info!(
        "LocalFileSystem::rename: target={:?}, new_name={}",
        target,
        new_name
    );
    match crud::rename(target, new_name, owner) {
        Ok(_) => {
            log::info!("LocalFileSystem::rename: Success");
            Ok(())
        }
        Err(e) => {
            log::error!("LocalFileSystem::rename: Failed - {}", e);
            Err(e)
        }
    }
}

fn delete_items_with_logging(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    log::info!("LocalFileSystem::delete_items: paths={:?}", paths);
    let (outcome, result) =
        crud::delete_items_partial(paths, owner, progress_callback, cancellation_token);
    match &result {
        Ok(()) => log::info!("LocalFileSystem::delete_items: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::delete_items: Failed - {} (deleted_any={})",
            e,
            outcome.deleted_any
        ),
    }
    (outcome, result)
}

fn delete_items_permanently_with_logging(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::delete_items_permanently: paths={:?}",
        paths
    );
    let (outcome, result) =
        crud::delete_items_permanently_partial(paths, owner, progress_callback, cancellation_token);
    match &result {
        Ok(()) => log::info!("LocalFileSystem::delete_items_permanently: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::delete_items_permanently: Failed - {} (deleted_any={})",
            e,
            outcome.deleted_any
        ),
    }
    (outcome, result)
}

#[allow(clippy::too_many_arguments)]
fn copy_items_with_logging(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: transfer::ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::copy_items: srcs={:?}, dest={:?}",
        srcs,
        dest
    );
    let (outcome, result) = transfer::copy_items_partial(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
        collect_verify_pairs,
    );
    match &result {
        Ok(()) => log::info!("LocalFileSystem::copy_items: Success"),
        // Leave the count of what was already transferred even on failure (#1720). "Failure" does
        // not mean "nothing happened".
        Err(e) => log::error!(
            "LocalFileSystem::copy_items: Failed - {} ({} items already transferred)",
            e,
            outcome.dests.len()
        ),
    }
    (outcome, result)
}

/// Whether moving `srcs` to `dest` makes the shell rewrite the contents (it becomes a copy plus a
/// delete) (#2621).
///
/// **Resolved per item.** Even siblings under the same parent can resolve to a different volume
/// if they are a mounted folder / junction (the same reason as the doc of `transfer_keys`). True
/// if even one differs from the destination. If it cannot be resolved, it falls to true — the side
/// where the error amounts to only a "slow move".
///
/// `identity` is [`acl::volume_identity_of`]. It is taken as a parameter so that tests can swap it
/// out.
fn move_rewrites_data(
    srcs: &[PathBuf],
    dest: &Path,
    identity: &dyn Fn(&Path) -> Option<Vec<u16>>,
) -> bool {
    let Some(dest_volume) = identity(dest) else {
        return true;
    };
    srcs.iter()
        .any(|src| identity(src).is_none_or(|v| v != dest_volume))
}

fn move_items_with_logging(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: transfer::ConflictHandling,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::move_items: srcs={:?}, dest={:?}",
        srcs,
        dest
    );
    let (outcome, result) = transfer::move_items_partial(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
    );
    match &result {
        Ok(()) => log::info!("LocalFileSystem::move_items: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::move_items: Failed - {} ({} items already transferred)",
            e,
            outcome.dests.len()
        ),
    }
    (outcome, result)
}
