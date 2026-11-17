//! The resolution backend for the cloud sync status (the shell property
//! `System.StorageProviderState`, #1105).
//!
//! A [`RoleResolver`] implementation that resolves `RoleKind::SyncStatus` of the visible-range role
//! resolution layer ([`crate::application::roles_updater`]). It opens the item's property store
//! with `SHGetPropertyStoreFromParsingName` and reads the value with `IPropertyStore::GetValue`. It
//! has no UI parts and is only responsible for connecting to an OS feature, so it is placed in
//! infrastructure rather than presentation (the same policy as [`super::thumbnail`]).
//!
//! **Why not the shell icon overlay**: On Windows 11 the sync status of OneDrive is not provided as
//! an overlay. The measurement in #898 found that, although the overlay handler's `IsMemberOf`
//! returns S_OK, both `SHGetFileInfoW` (`SHGFI_OVERLAYINDEX`) and
//! `IShellIconOverlay::GetOverlayIndex` return overlay 0, and that Explorer itself draws the status
//! not as an icon but in the "Status" column.
//!
//! **Cloud Files providers whose property is empty (#2092)**: In the sync root of iCloud for
//! Windows, `System.StorageProviderState` is `VT_EMPTY` for user files and folders (even in the
//! same sync root, `.localized` / `desktop.ini` have a value). For an item whose property route
//! returned no value, the attribute bits and the reparse tag (`dwReserved0`) are read with
//! `FindFirstFileW` and the status is derived with [`SyncStatus::from_cloud_file_attributes`]. A
//! non-cloud item has no REPARSE_POINT, so it stays `None` here too. The additional cost is one
//! directory query, which is negligible compared with the cost of opening the property store.
//!
//! **Placeholders are disguised by default** (measured 2026-09-14): when the process's
//! compatibility mode is `PHCM_DISGUISE_PLACEHOLDER` (this app's default;
//! `RtlQueryProcessPlaceholderCompatibilityMode` returned 1), cldflt hides
//! `FILE_ATTRIBUTE_REPARSE_POINT` and the reparse tag, so a hydrated iCloud file looks like `0x20`
//! (indistinguishable from an ordinary file) and a folder looks like `0x10` (`PINNED` / `UNPINNED`
//! / `RECALL_ON_DATA_ACCESS` are not hidden). That `0x420` / `0x9000601A` were visible from pwsh
//! was because pwsh was in expose mode. So only the attribute query is switched to
//! `PHCM_EXPOSE_PLACEHOLDERS` **per thread** and then put back ([`ExposePlaceholders`]). If the
//! whole process were set to expose, every item of OneDrive / iCloud would get the reparse
//! attribute, and a scan that decides with `is_reparse_point()` whether to descend into a folder
//! (export, search, etc.) would stop descending into OneDrive folders, so the scope is limited to
//! this one call. (A cloud-tag file has the `FileType::File` type since #2402, so it is not treated
//! as a `Symlink`.)
//!
//! COM has already been initialized as an STA (`COINIT_APARTMENTTHREADED`) by the Concurrent lane
//! of `JobManager` when each worker thread starts
//! ([`crate::infrastructure::com_scope::ComScope`]), so this module does no additional COM
//! initialization.

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::sync_status::SyncStatus;
use crate::infrastructure::win32_path;
use std::path::Path;
use std::sync::OnceLock;
use windows::Wdk::Storage::FileSystem::RtlSetThreadPlaceholderCompatibilityMode;
use windows::Win32::Foundation::{INVALID_HANDLE_VALUE, PROPERTYKEY};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FindClose, FindFirstFileW, WIN32_FIND_DATAW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, IPropertyStore, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{HSTRING, PCWSTR};

/// The canonical name of the shell property that represents the sync status.
///
/// The GUID + PID are not hard-coded; the key is looked up with `PSGetPropertyKeyFromName`. The
/// shell holds the property schema, so looking it up by name avoids a transcription mistake from
/// the SDK header.
const STORAGE_PROVIDER_STATE: &str = "System.StorageProviderState";

/// The `PROPERTYKEY` of `System.StorageProviderState`. Resolution is needed only once per process,
/// so it is cached (role resolution runs for every visible item, so propsys is not hit each time).
/// A resolution failure (the environment has no property schema) is remembered as `None`, and from
/// then on "no status" is always returned.
fn storage_provider_state_key() -> Option<&'static PROPERTYKEY> {
    static KEY: OnceLock<Option<PROPERTYKEY>> = OnceLock::new();
    KEY.get_or_init(|| {
        let name = HSTRING::from(STORAGE_PROVIDER_STATE);
        let mut key = PROPERTYKEY::default();
        // SAFETY: `name` lives as null-terminated UTF-16, and `key` is valid as a write target.
        let hr = unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut key) };
        hr.ok().map(|_| key)
    })
    .as_ref()
}

/// Returns the cloud sync status of the real path `path`. `None` for an item that is not a cloud
/// sync target (has neither the property nor a Cloud Files reparse point), or when retrieval
/// fails.
///
/// If `System.StorageProviderState` returns a value, it takes priority (OneDrive); if not, it falls
/// back to the attribute bits of a Cloud Files placeholder (iCloud for Windows, #2092).
///
/// It opens the shell's property store for every item and so involves I/O. Do not call it directly
/// from the UI thread; call it from a role resolution job (Concurrent lane).
pub fn get_sync_status(path: &Path) -> Option<SyncStatus> {
    storage_provider_state(path).or_else(|| {
        let (attributes, reparse_tag) = cloud_file_attributes(path)?;
        SyncStatus::from_cloud_file_attributes(attributes, reparse_tag)
    })
}

/// The sync status read from `System.StorageProviderState`. `None` if the property is absent
/// (`VT_EMPTY`) or retrieval fails.
fn storage_provider_state(path: &Path) -> Option<SyncStatus> {
    let key = storage_provider_state_key()?;
    let path_hstring = HSTRING::from(path.as_os_str());
    // SAFETY: `path_hstring` lives as null-terminated UTF-16 for the duration of the call. COM has
    // been STA-initialized on the worker thread. The obtained `IPropertyStore` / `PROPVARIANT` are
    // released by RAII.
    unsafe {
        let store: IPropertyStore =
            SHGetPropertyStoreFromParsingName(PCWSTR(path_hstring.as_ptr()), None, GPS_DEFAULT)
                .ok()?;
        let value = store.GetValue(key).ok()?;
        // For a non-cloud item the property itself is absent and VT_EMPTY is returned. This is not
        // a "retrieval failure" but "has no sync status", so it becomes an empty cell on the
        // caller's side.
        if value.is_empty() {
            return None;
        }
        let raw = u32::try_from(&value).ok()?;
        Some(SyncStatus::from_storage_provider_state(raw))
    }
}

/// `PHCM_EXPOSE_PLACEHOLDERS` of `PLACEHOLDER_COMPATIBILITY_MODE` (ntifs.h; windows-rs has the
/// function but no constant). It shows the placeholder's reparse point attribute and tag as they
/// are.
const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;

/// An RAII guard that sets the calling thread's placeholder compatibility mode to expose and
/// restores it on drop.
///
/// The per-thread mode takes priority over the process default (`PHCM_APPLICATION_DEFAULT` = 0,
/// inherit). `RtlSetThreadPlaceholderCompatibilityMode` returns the previous thread mode, so that
/// is restored as it is. When it returns a failure (a negative value), 0 (back to the process
/// default) is put in.
struct ExposePlaceholders {
    previous: i8,
}

impl ExposePlaceholders {
    fn new() -> Self {
        // SAFETY: It only changes the calling thread's state and takes neither arguments nor
        // pointers.
        let previous =
            unsafe { RtlSetThreadPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS) };
        Self {
            previous: previous.max(0),
        }
    }
}

impl Drop for ExposePlaceholders {
    fn drop(&mut self) {
        // SAFETY: Same as `new`.
        unsafe {
            RtlSetThreadPlaceholderCompatibilityMode(self.previous);
        }
    }
}

/// The attribute bits and the reparse tag (`WIN32_FIND_DATAW.dwReserved0`) of `path`. `None` for
/// absence or a query failure.
///
/// The tag has meaning only for an item with REPARSE_POINT set (otherwise it is a reserved value),
/// so 0 is returned when there is none. An abnormal name (trailing period / space, #1706) is made
/// to point at the name itself through the same entry as `get_item`
/// ([`win32_path::existing_item_wide`]).
///
/// The disguise is removed with [`ExposePlaceholders`] only during the query. Without that, cldflt
/// hides REPARSE_POINT and the tag, and a hydrated item cannot be told from an ordinary file (the
/// module doc).
fn cloud_file_attributes(path: &Path) -> Option<(u32, u32)> {
    let wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();
    let _expose = ExposePlaceholders::new();
    // SAFETY: `wide` lives as null-terminated UTF-16 for the duration of the call, and `find_data`
    // is valid as a write target. The obtained handle is closed immediately with `FindClose`
    // without continuing the enumeration.
    unsafe {
        let handle = FindFirstFileW(PCWSTR(wide.as_ptr()), &mut find_data).ok()?;
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let _ = FindClose(handle);
    }
    let attributes = find_data.dwFileAttributes;
    let reparse_tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        find_data.dwReserved0
    } else {
        0
    };
    Some((attributes, reparse_tag))
}

/// The resolution backend for the cloud sync status (#1105). When `RoleKind::SyncStatus` is
/// submitted, the submitter (`RolesController::submit_role_jobs`) picks it by kind.
pub struct SyncStatusResolver;

impl RoleResolver for SyncStatusResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        // By the selection wiring, only SyncStatus reaches this resolver. Any other kind is
        // returned as no status (returning an icon etc. would only be discarded by the caller's
        // kind/value consistency check, so here it falls to a meaningful "no status").
        if kind != RoleKind::SyncStatus {
            return Ok(RoleValue::SyncStatus(None));
        }
        Ok(RoleValue::SyncStatus(sync_status_for(item)))
    }
}

/// The sync status of one item. Only items whose real path may be handed to the shell are covered.
///
/// - A virtual path (cloud URL/ID, inside an archive, WSL share root) is excluded because the real
///   entity is not local or touching it has a side effect (#658).
/// - `..` ([`FileType::ParentDir`]) points at the parent folder itself, so showing that folder's
///   status on its own row would mislead. Explorer has no `..` row either.
fn sync_status_for(item: &RoleItem) -> Option<SyncStatus> {
    if item.is_virtual || item.file_type == FileType::ParentDir {
        return None;
    }
    get_sync_status(&item.path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::application::roles_updater::RoleValue;

    fn role_item(path: std::path::PathBuf, file_type: FileType, is_virtual: bool) -> RoleItem {
        RoleItem {
            index: 0,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            file_type,
            is_virtual,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        }
    }

    /// The key must be resolvable from the property name. If this fails, every item becomes "no
    /// status".
    #[test]
    fn storage_provider_state_key_resolves() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        assert!(
            storage_provider_state_key().is_some(),
            "the PROPERTYKEY of System.StorageProviderState must be resolvable"
        );
    }

    /// A local file that is not a cloud sync target has no property and becomes `None` (= an empty
    /// cell). The measurement (2026-07-31) also showed an empty value outside OneDrive.
    #[test]
    fn non_cloud_local_file_has_no_sync_status() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(get_sync_status(&path), None);
    }

    /// The domain's local constants (`cloud_file_bits`) must match the SDK constants of windows-rs.
    /// If this breaks, the attribute fallback looks at different bits.
    #[test]
    fn attribute_constants_match_windows_sdk() {
        use crate::domain::sync_status::cloud_file_bits;
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_UNPINNED,
        };
        use windows::Win32::System::SystemServices::{
            IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK,
        };
        assert_eq!(
            cloud_file_bits::REPARSE_POINT,
            FILE_ATTRIBUTE_REPARSE_POINT.0
        );
        assert_eq!(cloud_file_bits::PINNED, FILE_ATTRIBUTE_PINNED.0);
        assert_eq!(cloud_file_bits::UNPINNED, FILE_ATTRIBUTE_UNPINNED.0);
        assert_eq!(
            cloud_file_bits::RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        );
        assert_eq!(cloud_file_bits::IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD);
        assert_eq!(
            cloud_file_bits::IO_REPARSE_TAG_CLOUD_MASK,
            IO_REPARSE_TAG_CLOUD_MASK
        );
    }

    /// After the attribute query finishes, the thread's compatibility mode must be back to what it
    /// was. If it is not, a listing that runs later on the same worker thread sees every file of
    /// OneDrive / iCloud as a reparse point.
    #[test]
    fn placeholder_exposure_is_restored_after_the_query() {
        use windows::Wdk::Storage::FileSystem::RtlQueryThreadPlaceholderCompatibilityMode;
        let before = unsafe { RtlQueryThreadPlaceholderCompatibilityMode() };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        {
            let _expose = ExposePlaceholders::new();
            assert_eq!(
                unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
                PHCM_EXPOSE_PLACEHOLDERS
            );
        }
        assert_eq!(
            unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
            before
        );
        assert!(cloud_file_attributes(&path).is_some());
        assert_eq!(
            unsafe { RtlQueryThreadPlaceholderCompatibilityMode() },
            before
        );
    }

    /// A junction is a reparse point but not Cloud Files, so it becomes `None` after the tag is
    /// read. Fails when something other than `dwReserved0` is read as the tag, or when the
    /// decision is made on REPARSE alone without looking at the tag.
    #[test]
    fn junction_is_read_as_non_cloud_reparse_point() {
        use crate::domain::link::LinkKind;
        use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
        // `get_sync_status` goes through the property route first. If `PSGetPropertyKeyFromName`
        // fails because COM is not initialized, `None` is left in the `OnceLock` and the other
        // tests in the same process suffer collateral damage.
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = crate::infrastructure::local_filesystem::link::create_link(
            dir.path(),
            "junction",
            &target,
            LinkKind::Junction,
        )
        .unwrap();
        let (attributes, tag) =
            cloud_file_attributes(&link).expect("junction attributes can be read");
        assert_ne!(attributes & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);
        assert_eq!(tag, IO_REPARSE_TAG_MOUNT_POINT);
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(attributes, tag),
            None
        );
        assert_eq!(get_sync_status(&link), None);
        // An ordinary file has no REPARSE_POINT and its tag is 0.
        let plain = dir.path().join("plain.txt");
        std::fs::write(&plain, b"x").unwrap();
        let (attributes, tag) = cloud_file_attributes(&plain).unwrap();
        assert_eq!(attributes & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);
        assert_eq!(tag, 0);
    }

    /// In the iCloud for Windows synced folder on the development machine, a user file and a folder
    /// whose property is empty must become "Available on this device" through the attribute
    /// fallback (the real-machine observation point of #2092; it calls the same API as the app
    /// directly in the same environment). In an environment without the folder it passes without
    /// verifying anything.
    #[test]
    #[ignore = "requires the iCloud for Windows synced folder (%USERPROFILE%\\iCloudDrive) on the dev machine"]
    fn icloud_drive_items_resolve_via_attribute_fallback() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let Some(profile) = std::env::var_os("USERPROFILE") else {
            return;
        };
        let root = std::path::PathBuf::from(profile).join("iCloudDrive");
        if !root.is_dir() {
            eprintln!("skip: {} does not exist", root.display());
            return;
        }
        let mut checked = 0;
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let path = entry.path();
            let is_pdf = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            let is_desktop = path.file_name().is_some_and(|n| n == "Desktop");
            if !(is_pdf || is_desktop) {
                continue;
            }
            assert_eq!(
                storage_provider_state(&path),
                None,
                "{}: the premise (empty property) has changed",
                path.display()
            );
            let probe = cloud_file_attributes(&path);
            assert_eq!(
                get_sync_status(&path),
                Some(SyncStatus::AvailableOnDevice),
                "{} attrs/tag = {:X?}",
                path.display(),
                probe
            );
            checked += 1;
        }
        assert!(
            checked > 0,
            "there is neither a *.pdf nor a Desktop directly under iCloudDrive"
        );
        eprintln!("checked {checked} items");
    }

    /// A path that does not exist is an error but returns `None` without panicking.
    #[test]
    fn missing_path_returns_none() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(get_sync_status(&dir.path().join("no_such_file")), None);
    }

    /// A virtual path is not handed to the shell (cloud URL/ID, inside an archive, WSL share root).
    /// If this leaks, merely opening the `wsl://` list starts the distribution (#658).
    #[test]
    fn virtual_items_are_not_resolved() {
        let item = role_item("gdrive://abc123".into(), FileType::File, true);
        assert_eq!(sync_status_for(&item), None);
    }

    /// `..` is excluded because it points at the parent folder itself (the parent's status is not
    /// shown on its own row).
    #[test]
    fn parent_dir_row_is_not_resolved() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let item = role_item(dir.path().to_path_buf(), FileType::ParentDir, false);
        assert_eq!(sync_status_for(&item), None);
    }

    /// The resolver returns "no status" without panicking even for a kind other than `SyncStatus`.
    #[test]
    fn resolver_returns_sync_status_value() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let item = role_item("gdrive://abc123".into(), FileType::File, true);
        for kind in [RoleKind::SyncStatus, RoleKind::Icon] {
            let value = SyncStatusResolver.resolve(&item, kind).unwrap();
            assert!(matches!(value, RoleValue::SyncStatus(None)), "{kind:?}");
        }
    }
}
