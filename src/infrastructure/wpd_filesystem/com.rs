//! A thin layer over the WPD COM API (#1401).
//!
//! It wraps device enumeration (`IPortableDeviceManager`) and the operations on one opened device
//! ([`WpdSession`]) into functions that exchange only `String` and [`WpdObject`]. COM types are not
//! let out of this file.
//!
//! # Apartments and `Send`
//!
//! The sessions of the connection pool are lent across threads (the enumeration worker thread, the
//! STA job threads, the UI thread). The device is created with **`PortableDeviceFTM`** (an
//! implementation that aggregates the free-threaded marshaler). An FTM object can be called
//! directly from any apartment without a proxy, so a [`WpdSession`] may be handed to another thread
//! (`unsafe impl Send`). If it is created with `PortableDevice` (the default apartment-threaded
//! implementation), a call from any apartment other than the one that created it gives
//! `RPC_E_WRONG_THREAD`.
//!
//! **Even with FTM, it becomes unusable when the apartment it was created in disappears**
//! (measured on a real machine, A208SH). Originally a `ComScope` (STA) was taken and released for
//! each call, so on a thread where COM was not initialized, that thread's STA was torn down right
//! after opening, and subsequent calls gave `E_INVALIDARG` (0x80070057). If the process has no
//! other COM user (tests), it crashes with ACCESS_VIOLATION on release. Even for the same call
//! sequence, everything succeeds from a thread that kept its initialization throughout.
//!
//! So, with the following two points, WPD objects are made to live in an **apartment that does not
//! disappear (the process's MTA)**.
//!
//! - The process's MTA is kept alive with `CoIncrementMTAUsage` ([`keep_process_mta`]. Exactly
//!   once, never released).
//! - The device is opened on an MTA thread ([`WpdSession::open`] creates it on a throwaway MTA
//!   thread and returns it). The entrance of each call is [`mta_scope`] — only a thread that is
//!   uninitialized is put into the MTA, and STA threads (jobs, UI) are used as they are (it is
//!   FTM, so it can be called directly from an STA too).

use super::object_tree::{ObjectSource, ROOT_ID, WpdObject, WpdObjectKind};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::com_scope::ComScope;
use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime};
use windows::Win32::Devices::PortableDevices::{
    E_WPD_DEVICE_IS_HUNG, E_WPD_DEVICE_NOT_OPEN, IEnumPortableDeviceObjectIDs, IPortableDevice,
    IPortableDeviceContent, IPortableDeviceDataStream, IPortableDeviceKeyCollection,
    IPortableDeviceManager, IPortableDevicePropVariantCollection, IPortableDeviceProperties,
    IPortableDeviceValues, PORTABLE_DEVICE_DELETE_NO_RECURSION,
    PORTABLE_DEVICE_DELETE_WITH_RECURSION, PortableDeviceFTM, PortableDeviceKeyCollection,
    PortableDeviceManager, PortableDevicePropVariantCollection, PortableDeviceValues,
    WPD_CLIENT_DESIRED_ACCESS, WPD_CLIENT_MAJOR_VERSION, WPD_CLIENT_MINOR_VERSION, WPD_CLIENT_NAME,
    WPD_CLIENT_REVISION, WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, WPD_CONTENT_TYPE_FOLDER,
    WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE, WPD_OBJECT_CONTENT_TYPE,
    WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_FORMAT, WPD_OBJECT_FORMAT_PROPERTIES_ONLY,
    WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE, WPD_RESOURCE_DEFAULT,
};
use windows::Win32::Foundation::{
    E_ACCESSDENIED, E_NOTIMPL, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_BUSY,
    ERROR_DEV_NOT_EXIST, ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_UNREACHABLE, ERROR_FILE_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_NOT_FOUND, ERROR_NOT_READY, ERROR_NOT_SUPPORTED,
    ERROR_PATH_NOT_FOUND, ERROR_SEM_TIMEOUT, FILETIME, GENERIC_READ, GENERIC_WRITE, PROPERTYKEY,
    WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantClear, PropVariantToFileTime,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree, IStream,
    STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{PSTF_UTC, VT_DATE, VT_ERROR, VT_LPWSTR};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR};

/// Keeps the process's MTA alive from now on (module doc).
///
/// An MTA is torn down when not a single thread remains in it, and the WPD objects living there
/// become unusable. `CoIncrementMTAUsage` holds the MTA without owning a thread (Windows 8 and
/// later). The cookie is not released — WPD objects remain in the pool and the cache, and it
/// cannot be counted when the last one will disappear.
fn keep_process_mta() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a COM call with no arguments. Even if it fails, subsequent calls just return COM
        // errors.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::warn!("WPD: CoIncrementMTAUsage failed: {e}");
        }
    });
}

/// COM initialization while WPD is called. Only an uninitialized thread is put into the MTA, and
/// released when leaving ([`ComScope::new_mta`]).
///
/// On a thread that is already an STA (jobs, UI), it does nothing (an FTM object can be called
/// directly from an STA too). The MTA is kept alive by [`keep_process_mta`], so the objects do not
/// disappear even when it is released.
fn mta_scope() -> ComScope {
    keep_process_mta();
    ComScope::new_mta()
}

/// Writes the start and end of each WPD call to the debug log (`RUST_LOG=debug`).
///
/// MTP processes requests to one device serially, and if one unfinished transfer exists, all other
/// requests are made to wait. When it stalls, which call has not returned can be known from the
/// outside only through this log.
struct Trace {
    op: &'static str,
    detail: String,
    started: std::time::Instant,
}

impl Trace {
    fn new(op: &'static str, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        log::debug!(
            "WPD {op} start {detail} [{:?}]",
            std::thread::current().id()
        );
        Self {
            op,
            detail,
            started: std::time::Instant::now(),
        }
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        log::debug!(
            "WPD {} end {} in {:?} [{:?}]",
            self.op,
            self.detail,
            self.started.elapsed(),
            std::thread::current().id()
        );
    }
}

/// One connected device (an enumeration result).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeviceInfo {
    /// The PnP device ID (`\\?\usb#vid_…#{6ac27878-…}`). Passed to `IPortableDevice::Open`.
    pub pnp_id: String,
    /// The user-facing name (such as "Pixel 8"). Empty if it could not be obtained.
    pub friendly_name: String,
}

/// Enumerates the connected WPD devices.
///
/// `RefreshDeviceList` is called every time — the manager caches the list as of its creation, and
/// without the call, plugging and unplugging is not reflected. The enumeration only looks up the
/// OS's device list and does not talk to the devices (calling it from the UI thread does not wait
/// for a device's response).
pub(crate) fn enumerate_devices() -> Result<Vec<DeviceInfo>, AppError> {
    let _com = mta_scope();
    // SAFETY: COM calls. The returned PWSTR comes from CoTaskMemAlloc and is freed here.
    unsafe {
        let manager: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)
                .map_err(map_hresult)?;
        let _ = manager.RefreshDeviceList();
        let mut count = 0u32;
        manager
            .GetDevices(std::ptr::null_mut(), &mut count)
            .map_err(map_hresult)?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut ids = vec![PWSTR::null(); count as usize];
        manager
            .GetDevices(ids.as_mut_ptr(), &mut count)
            .map_err(map_hresult)?;
        let mut devices = Vec::with_capacity(count as usize);
        for id in ids.into_iter().take(count as usize) {
            if id.is_null() {
                continue;
            }
            let pnp_id = id.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id.0 as _));
            let friendly_name = friendly_name(&manager, &pnp_id).unwrap_or_default();
            devices.push(DeviceInfo {
                pnp_id,
                friendly_name,
            });
        }
        Ok(devices)
    }
}

/// `GetDeviceFriendlyName` is called twice (length → body).
unsafe fn friendly_name(manager: &IPortableDeviceManager, pnp_id: &str) -> Option<String> {
    let id = HSTRING::from(pnp_id);
    let mut len = 0u32;
    // SAFETY: a query for the length (null buffer) → a write into the allocated buffer.
    unsafe {
        manager
            .GetDeviceFriendlyName(&id, PWSTR::null(), &mut len)
            .ok()?;
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        manager
            .GetDeviceFriendlyName(&id, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// One opened device. It becomes a session of the connection pool.
pub(crate) struct WpdSession {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    /// The user-facing device name (plugged into the message of [`AppError::DeviceBusy`]).
    name: String,
}

// SAFETY: the device is created with `PortableDeviceFTM`, and the interfaces obtained from it are
// entities that aggregate the free-threaded marshaler, so they can be called directly from any
// apartment (module doc). The pool lends one session to only one thread at a time.
unsafe impl Send for WpdSession {}

impl Drop for WpdSession {
    fn drop(&mut self) {
        // COM is not initialized here. If it were initialized and released at the end of Drop, the
        // fields (interfaces) would be released after that, so on an uninitialized thread the
        // release would happen after it was released. The objects live in the MTA and the MTA is
        // kept alive (module doc), so they may be released from any thread.
        // SAFETY: a COM call. Even if closing fails, the reference release closes it, so the
        // result is not looked at.
        unsafe {
            let _ = self.device.Close();
        }
    }
}

impl WpdSession {
    /// Opens the device `pnp_id`. If it cannot be opened for reading and writing, it is reopened
    /// read-only (some devices, such as PTP cameras, refuse write access).
    ///
    /// So that the object lives in the MTA even when the caller's thread is an STA (jobs, UI), it
    /// is created on a throwaway MTA thread and returned (module doc). If it were created on the
    /// STA, a session lent out from the pool after that job thread ended would become unusable.
    ///
    /// When it cannot be opened, it is mapped by [`open_error`] (`name` is the device name plugged
    /// into its message).
    pub(crate) fn open(pnp_id: &str, name: &str) -> Result<Self, AppError> {
        let _trace = Trace::new("open", pnp_id);
        let id = pnp_id.to_string();
        let device_name = name.to_string();
        let opened = std::thread::spawn(move || {
            let _com = mta_scope();
            let id = HSTRING::from(id.as_str());
            // Opening changes nothing, so if it is occupied, wait and redo (for example, when
            // opening a second session while the first is mid-transfer).
            match retry_busy("open", || {
                Self::open_with(&id, &device_name, GENERIC_READ.0 | GENERIC_WRITE.0)
            }) {
                Err(e) if is_access_denied(&e) => retry_busy("open", || {
                    Self::open_with(&id, &device_name, GENERIC_READ.0)
                }),
                other => other,
            }
        })
        .join();
        finish_open(opened, pnp_id, name)
    }

    fn open_with(id: &HSTRING, name: &str, access: u32) -> windows::core::Result<Self> {
        // SAFETY: COM calls.
        unsafe {
            let info: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
            info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("NextFiler"))?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
            // At the default anonymous level, the driver cannot identify the caller and refuses
            // some operations.
            info.SetUnsignedIntegerValue(
                &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                SECURITY_IMPERSONATION.0,
            )?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, access)?;
            let device: IPortableDevice =
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)?;
            device.Open(id, &info)?;
            let content = device.Content()?;
            let properties = content.Properties()?;
            Ok(Self {
                device,
                content,
                properties,
                name: name.to_string(),
            })
        }
    }

    /// Looks up the metadata of the one object `object_id`.
    pub(crate) fn object(&self, object_id: &str) -> Result<WpdObject, AppError> {
        let _trace = Trace::new("object", object_id);
        let _com = mta_scope();
        // SAFETY: COM calls.
        unsafe {
            let keys = metadata_keys().map_err(map_hresult)?;
            let values = retry_busy("object", || {
                self.properties.GetValues(&HSTRING::from(object_id), &keys)
            })
            .map_err(|e| self.read_error(e))?;
            // An object whose name cannot be read is not called "absent" (it may be a real object.
            // `WpdObjectKind::Unreadable`). Unreadable = returned as an I/O failure.
            if is_unreadable(&values) {
                return Err(AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-device-item-unreadable",
                        object_id.to_string(),
                    )
                    .into_io(io::ErrorKind::Other),
                ));
            }
            Ok(to_object(object_id, &values))
        }
    }

    /// Enumerates the IDs of the child objects directly under `parent_id`.
    ///
    /// If it is occupied, the enumeration is redone from the start (redoing only the `Next` in the
    /// middle gives no guarantee how far the enumerator had advanced).
    fn child_ids(&self, parent_id: &str) -> Result<Vec<String>, AppError> {
        let _trace = Trace::new("child_ids", parent_id);
        retry_busy("child_ids", || self.enumerate_child_ids(parent_id))
            .map_err(|e| self.read_error(e))
    }

    fn enumerate_child_ids(&self, parent_id: &str) -> windows::core::Result<Vec<String>> {
        // SAFETY: COM calls. The PWSTR that `Next` returned comes from CoTaskMemAlloc and is freed
        // here.
        unsafe {
            let ids: IEnumPortableDeviceObjectIDs =
                self.content
                    .EnumObjects(0, &HSTRING::from(parent_id), None)?;
            let mut out = Vec::new();
            let mut batch = [PWSTR::null(); 64];
            loop {
                let mut fetched = 0u32;
                let hr = ids.Next(&mut batch, &mut fetched);
                for id in batch.iter_mut().take(fetched as usize) {
                    if !id.is_null() {
                        out.push(id.to_string().unwrap_or_default());
                        CoTaskMemFree(Some(id.0 as _));
                        *id = PWSTR::null();
                    }
                }
                if hr.is_err() {
                    return Err(hr.into());
                }
                // It ends on S_FALSE (fewer than requested) or 0 items.
                if hr != HRESULT(0) || fetched == 0 {
                    break;
                }
            }
            Ok(out)
        }
    }

    /// Maps a read-side failure to [`AppError`]. If it is still `ERROR_BUSY` after waiting with
    /// [`retry_busy`], [`AppError::DeviceBusy`] (guidance for a transfer in progress). On a real
    /// machine, A208SH, when a download stream whose reading had stopped existed, even after
    /// waiting 1 second the start of a download in another session was refused (wpd.md §7.1). A
    /// jammed device becomes [`AppError::DeviceUnresponsive`] (#3331; see [`read_error_of`]).
    fn read_error(&self, e: windows::core::Error) -> AppError {
        read_error_of(e, &self.name)
    }

    /// Creates a folder under `parent_id` and returns the new object ID.
    pub(crate) fn create_folder(&self, parent_id: &str, name: &str) -> Result<String, AppError> {
        let _trace = Trace::new("create_folder", format!("{parent_id}/{name}"));
        let _com = mta_scope();
        // SAFETY: COM calls. The returned ID comes from CoTaskMemAlloc and is freed here.
        unsafe {
            let values = new_object_values(
                parent_id,
                name,
                &WPD_CONTENT_TYPE_FOLDER,
                &WPD_OBJECT_FORMAT_PROPERTIES_ONLY,
                None,
            )
            .map_err(map_hresult)?;
            let mut id = PWSTR::null();
            self.content
                .CreateObjectWithPropertiesOnly(&values, &mut id)
                .map_err(map_hresult)?;
            Ok(take_pwstr(id))
        }
    }

    /// Opens a stream for writing a file of `size` bytes under `parent_id`.
    ///
    /// WPD requires the size to be declared when an object is created (MTP's SendObjectInfo). The
    /// data is written to the returned stream and committed with [`WpdUpload::commit`]. If it is
    /// discarded without committing, the object is not created.
    pub(crate) fn begin_upload(
        &self,
        parent_id: &str,
        name: &str,
        size: u64,
    ) -> Result<WpdUpload, AppError> {
        let _trace = Trace::new("begin_upload", format!("{parent_id}/{name} ({size} bytes)"));
        let _com = mta_scope();
        // SAFETY: COM calls.
        unsafe {
            let values = new_object_values(
                parent_id,
                name,
                &WPD_CONTENT_TYPE_GENERIC_FILE,
                &WPD_OBJECT_FORMAT_UNSPECIFIED,
                Some(size),
            )
            .map_err(map_hresult)?;
            let mut stream: Option<IStream> = None;
            let mut optimal = 0u32;
            self.content
                .CreateObjectWithPropertiesAndData(
                    &values,
                    &mut stream,
                    &mut optimal,
                    std::ptr::null_mut(),
                )
                .map_err(map_hresult)?;
            let stream = stream.ok_or_else(|| {
                AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-device-failed",
                        "WPD did not return an upload stream",
                    )
                    .into_io(io::ErrorKind::Other),
                )
            })?;
            Ok(WpdUpload {
                stream,
                buffer_size: optimal.clamp(4096, 1 << 20) as usize,
            })
        }
    }

    /// Opens a stream for reading the default resource of `object_id` (the contents of the file).
    pub(crate) fn open_download(&self, object_id: &str) -> Result<WpdDownload, AppError> {
        let _trace = Trace::new("open_download", object_id);
        let _com = mta_scope();
        // SAFETY: COM calls.
        unsafe {
            let stream = retry_busy("open_download", || {
                let resources = self.content.Transfer()?;
                let mut stream: Option<IStream> = None;
                let mut optimal = 0u32;
                resources.GetStream(
                    &HSTRING::from(object_id),
                    &WPD_RESOURCE_DEFAULT,
                    STGM_READ.0,
                    &mut optimal,
                    &mut stream,
                )?;
                Ok(stream)
            })
            .map_err(|e| self.read_error(e))?;
            let stream = stream.ok_or_else(|| {
                AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-device-failed",
                        "WPD did not return a download stream",
                    )
                    .into_io(io::ErrorKind::Other),
                )
            })?;
            Ok(WpdDownload { stream })
        }
    }

    /// Deletes `object_id` (together with everything under it). On a device that does not accept
    /// recursive deletion, the children are deleted one by one first, and then the object itself.
    pub(crate) fn delete(&self, object_id: &str) -> Result<(), AppError> {
        let _trace = Trace::new("delete", object_id);
        let _com = mta_scope();
        match self.delete_with(object_id, true) {
            Err(e) if is_not_supported(&e) => self.delete_bottom_up(object_id),
            other => other,
        }
    }

    /// Deletes only `object_id` itself (the device refuses if it has children). For deleting an
    /// empty folder.
    pub(crate) fn delete_single(&self, object_id: &str) -> Result<(), AppError> {
        let _trace = Trace::new("delete_single", object_id);
        let _com = mta_scope();
        self.delete_with(object_id, false)
    }

    fn delete_bottom_up(&self, object_id: &str) -> Result<(), AppError> {
        for child in self.child_ids(object_id)? {
            self.delete_bottom_up(&child)?;
        }
        self.delete_with(object_id, false)
    }

    fn delete_with(&self, object_id: &str, recursive: bool) -> Result<(), AppError> {
        // SAFETY: COM calls.
        unsafe {
            let ids: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(map_hresult)?;
            ids.Add(&PROPVARIANT::from(object_id))
                .map_err(map_hresult)?;
            // `Delete` requires a collection of VT_LPWSTR (`From<&str>` makes a VT_BSTR).
            ids.ChangeType(VT_LPWSTR.0).map_err(map_hresult)?;
            let options = if recursive {
                PORTABLE_DEVICE_DELETE_WITH_RECURSION
            } else {
                PORTABLE_DEVICE_DELETE_NO_RECURSION
            };
            // Even when a deletion is refused per item, the call returns `S_FALSE` (`Ok` in
            // windows-rs), and the failure is carried in the result collection as `VT_ERROR`. If it
            // is not looked at, a refused deletion turns into success, and it vanishes from the
            // cache and is recorded as deleted (review of PR #2753).
            let mut results: Option<IPortableDevicePropVariantCollection> = None;
            self.content
                .Delete(options.0 as u32, &ids, &mut results)
                .map_err(map_hresult)?;
            let codes = match &results {
                Some(results) => item_codes(results).map_err(map_hresult)?,
                None => Vec::new(),
            };
            match first_item_error(&codes) {
                Some(code) => Err(map_hresult(windows::core::Error::from_hresult(code))),
                None => Ok(()),
            }
        }
    }

    /// Renames `object_id`. A device that does not accept rewriting the name gives
    /// [`AppError::Unsupported`].
    pub(crate) fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
        let _trace = Trace::new("rename", format!("{object_id} -> {new_name}"));
        let _com = mta_scope();
        // SAFETY: COM calls.
        unsafe {
            let values: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                    .map_err(map_hresult)?;
            let name = HSTRING::from(new_name);
            values
                .SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name)
                .map_err(map_hresult)?;
            let results = self
                .properties
                .SetValues(&HSTRING::from(object_id), &values)
                .map_err(map_hresult)?;
            // Even if the call as a whole succeeds, a per-property failure is carried in the result
            // collection as VT_ERROR.
            if let Ok(hr) = results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME)
                && hr.is_err()
            {
                return Err(map_hresult(hr.into()));
            }
            // The display name (WPD_OBJECT_NAME) is aligned too. Even if refused, the real name has
            // already changed, so it is ignored.
            if let Ok(display) = CoCreateInstance::<_, IPortableDeviceValues>(
                &PortableDeviceValues,
                None,
                CLSCTX_INPROC_SERVER,
            ) && display.SetStringValue(&WPD_OBJECT_NAME, &name).is_ok()
            {
                let _ = self
                    .properties
                    .SetValues(&HSTRING::from(object_id), &display);
            }
            Ok(())
        }
    }
}

impl ObjectSource for WpdSession {
    fn device_name(&self) -> String {
        self.name.clone()
    }

    fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
        let _com = mta_scope();
        let ids = self.child_ids(parent_id)?;
        // SAFETY: COM calls.
        let keys = unsafe { metadata_keys() }.map_err(map_hresult)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            // SAFETY: COM calls.
            match retry_busy("children", || unsafe {
                self.properties
                    .GetValues(&HSTRING::from(id.as_str()), &keys)
            }) {
                Ok(values) => out.push(unsafe { to_object(&id, &values) }),
                // An item that vanished between the enumeration and the fetch is skipped (it can
                // race with an operation on the device side).
                Err(e) if matches!(map_hresult(e.clone()), AppError::PathNotFound(_)) => {}
                Err(e) => return Err(self.read_error(e)),
            }
        }
        // Directly under the root, only functional objects (storages) are shown.
        if parent_id == ROOT_ID {
            out.retain(|o| o.kind == WpdObjectKind::Storage);
        }
        Ok(out)
    }

    fn object(&self, id: &str) -> Result<WpdObject, AppError> {
        WpdSession::object(self, id)
    }
}

/// A stream during an upload. Committed by [`commit`](Self::commit), and discarded if only
/// dropped.
pub(crate) struct WpdUpload {
    stream: IStream,
    buffer_size: usize,
}

// SAFETY: the same as [`WpdSession`] (a stream obtained from an FTM device).
unsafe impl Send for WpdUpload {}

impl WpdUpload {
    /// The write unit the device wants (too small or too large is rounded).
    pub(crate) fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    /// Writes `buf` through to the end.
    pub(crate) fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        let _com = mta_scope();
        while !buf.is_empty() {
            let mut written = 0u32;
            let chunk = buf.len().min(u32::MAX as usize) as u32;
            // SAFETY: a COM call. `buf` stays alive during the call.
            let hr = unsafe {
                self.stream
                    .Write(buf.as_ptr().cast(), chunk, Some(&mut written))
            };
            if hr.is_err() {
                return Err(io_error_of(hr.into()));
            }
            if written == 0 {
                return Err(ErrorDetail::with_diagnostic(
                    "error-detail-device-failed",
                    "WPD stream wrote 0 bytes",
                )
                .into_io(ErrorKind::WriteZero));
            }
            buf = &buf[written as usize..];
        }
        Ok(())
    }

    /// Commits the write and returns the ID of the created object.
    pub(crate) fn commit(self) -> Result<String, AppError> {
        let _trace = Trace::new("commit", String::new());
        let _com = mta_scope();
        // SAFETY: COM calls.
        unsafe {
            self.stream.Commit(STGC_DEFAULT).map_err(map_hresult)?;
            let data: IPortableDeviceDataStream = self.stream.cast().map_err(map_hresult)?;
            let id = data.GetObjectID().map_err(map_hresult)?;
            Ok(take_pwstr(id))
        }
    }

    /// Discards the write in progress (so no half-baked object is left on the device).
    pub(crate) fn cancel(self) {
        let _trace = Trace::new("cancel", String::new());
        let _com = mta_scope();
        // SAFETY: COM calls. Even if it fails, Commit was not called, so the object is not
        // committed.
        unsafe {
            if let Ok(data) = self.stream.cast::<IPortableDeviceDataStream>() {
                let _ = data.Cancel();
            }
        }
    }
}

/// A stream during a download.
pub(crate) struct WpdDownload {
    stream: IStream,
}

// SAFETY: the same as [`WpdSession`] (a stream obtained from an FTM device).
unsafe impl Send for WpdDownload {}

// A Drop only to leave the end of reading in the debug log. While a download is left open the
// device refuses other requests with `ERROR_BUSY`, so this makes it possible to trace, when it
// stalls, whether "reading finished and it was released".
impl Drop for WpdDownload {
    fn drop(&mut self) {
        log::debug!("WPD download released [{:?}]", std::thread::current().id());
    }
}

impl WpdDownload {
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let _com = mta_scope();
        let mut read = 0u32;
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: a COM call. `buf` stays alive during the call.
        let hr = unsafe {
            self.stream
                .Read(buf.as_mut_ptr().cast(), len, Some(&mut read))
        };
        if hr.is_err() {
            return Err(io_error_of(hr.into()));
        }
        Ok(read as usize)
    }
}

/// The set of properties fetched by enumeration and stat.
unsafe fn metadata_keys() -> windows::core::Result<IPortableDeviceKeyCollection> {
    // SAFETY: COM calls.
    unsafe {
        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
        for key in [
            &WPD_OBJECT_NAME,
            &WPD_OBJECT_ORIGINAL_FILE_NAME,
            &WPD_OBJECT_CONTENT_TYPE,
            &WPD_OBJECT_SIZE,
            &WPD_OBJECT_DATE_MODIFIED,
            &WPD_OBJECT_PARENT_ID,
        ] {
            keys.Add(key)?;
        }
        Ok(keys)
    }
}

/// Takes the `VT_ERROR` values (HRESULT) out of the per-item result collection, in order. An
/// element that is not `VT_ERROR` (some implementations express success that way) is `None`.
unsafe fn item_codes(
    results: &IPortableDevicePropVariantCollection,
) -> windows::core::Result<Vec<Option<HRESULT>>> {
    // SAFETY: COM calls. `GetAt` duplicates the value into the write destination, so it may be
    // released here.
    unsafe {
        let mut count = 0u32;
        // The windows-rs metadata declares the output argument as `*const`, but it is actually
        // written to. So as not to make it write through a shared reference, a raw pointer is made
        // from a mutable place and passed.
        results.GetCount(std::ptr::addr_of_mut!(count))?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let mut value = PROPVARIANT::default();
            results.GetAt(i, std::ptr::addr_of_mut!(value))?;
            let code = (value.vt() == VT_ERROR)
                .then(|| HRESULT(value.Anonymous.Anonymous.Anonymous.scode));
            let _ = PropVariantClear(&mut value);
            out.push(code);
        }
        Ok(out)
    }
}

/// The first failure (a `VT_ERROR` failure code) among the per-item results. `None` if all
/// succeeded.
fn first_item_error(codes: &[Option<HRESULT>]) -> Option<HRESULT> {
    codes.iter().flatten().copied().find(|hr| hr.is_err())
}

/// Whether it is an object that appears in the enumeration but whose name cannot be read
/// ([`WpdObjectKind::Unreadable`]).
///
/// Measured in DCIM on a real machine, A208SH, while its screen was locked: for all 5 children,
/// `GetValues` succeeded but the name, original file name, size and modification time became
/// `ERROR_NOT_FOUND` per property, and only the ID and kind were returned (after unlocking and
/// replugging, the same 5 items of DCIM came back with names). Listed as they are, the ID (`oB44`)
/// appears instead of the name, and opening one makes the device not respond, waiting until
/// `ERROR_DEVICE_UNREACHABLE`. It cannot be told whether the handle really vanished or is just
/// unreadable because of the lock, so it is not shown in listings and not used as ground for
/// absence.
/// It applies only when both names are `ERROR_NOT_FOUND` together (if either can be obtained, it is
/// readable).
unsafe fn is_unreadable(values: &IPortableDeviceValues) -> bool {
    let not_found = win32(ERROR_NOT_FOUND);
    // SAFETY: COM calls. If a value is not VT_ERROR it becomes Err and falls to the "has not
    // vanished" side.
    unsafe {
        [&WPD_OBJECT_NAME, &WPD_OBJECT_ORIGINAL_FILE_NAME]
            .into_iter()
            .all(|key| values.GetErrorValue(key).is_ok_and(|hr| hr == not_found))
    }
}

/// Builds a [`WpdObject`] from the fetched properties. Missing values fall to the default (which
/// properties are supported depends on the device, and anything other than the name may be
/// missing).
unsafe fn to_object(id: &str, values: &IPortableDeviceValues) -> WpdObject {
    // SAFETY: COM calls.
    unsafe {
        let content_type = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).ok();
        let kind = match content_type {
            _ if is_unreadable(values) => WpdObjectKind::Unreadable,
            Some(t) if t == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT => WpdObjectKind::Storage,
            Some(t) if t == WPD_CONTENT_TYPE_FOLDER => WpdObjectKind::Folder,
            _ => WpdObjectKind::File,
        };
        // The real name is ORIGINAL_FILE_NAME. A storage (a functional object) has only NAME.
        let name = string_value(values, &WPD_OBJECT_ORIGINAL_FILE_NAME)
            .filter(|s| !s.is_empty())
            .or_else(|| string_value(values, &WPD_OBJECT_NAME))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.to_string());
        let size = if kind == WpdObjectKind::File {
            values
                .GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE)
                .unwrap_or(0)
        } else {
            0
        };
        let modified = values
            .GetValue(&WPD_OBJECT_DATE_MODIFIED)
            .ok()
            .and_then(|v| system_time_of(&v));
        // `None` when the device does not report it (the path check then compares the name only).
        let parent_id = string_value(values, &WPD_OBJECT_PARENT_ID).filter(|s| !s.is_empty());
        WpdObject {
            id: id.to_string(),
            name,
            kind,
            size,
            modified,
            parent_id,
        }
    }
}

unsafe fn string_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: a COM call. The returned PWSTR comes from CoTaskMemAlloc and is freed here.
    unsafe { values.GetStringValue(key).ok().map(|p| take_pwstr(p)) }
}

/// Converts a WPD date-time to a [`SystemTime`].
///
/// `WPD_OBJECT_DATE_MODIFIED` is a `VT_DATE` holding the device's **local wall clock** without a
/// time zone, and Explorer shows it as local time as is (measured on an Android MTP device,
/// A208SH; whether a device whose MTP date string carries `Z` or `±hhmm` gets a converted value
/// from the driver is not measured). `PropVariantToFileTime` reads a `VT_DATE` as UTC and
/// `pstfOut` names the zone of its *output*, so `PSTF_UTC` hands the wall clock back unshifted;
/// `PSTF_LOCAL` added the UTC offset once more, and the list showed the time ahead by twice the
/// offset (#3062). The wall clock is then resolved as local time by the same helper as the MS-DOS
/// times of archives, which also settles DST folds.
///
/// Any other type is refused: `PropVariantToFileTime` would also accept a `VT_FILETIME` (an
/// absolute UTC instant), which this reading would shift by the offset.
fn system_time_of(value: &PROPVARIANT) -> Option<SystemTime> {
    // SAFETY: reads the type tag, which every PROPVARIANT has.
    if unsafe { value.Anonymous.Anonymous.vt } != VT_DATE {
        return None;
    }
    // SAFETY: a read-only conversion of a VT_DATE.
    let ft: FILETIME = unsafe { PropVariantToFileTime(value, PSTF_UTC) }.ok()?;
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    // FILETIME counts 100ns units from 1601-01-01. A time before 1970 (including the OLE zero
    // date, 1899-12-30, that a device without a value may report) is treated as no value.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_unix = i64::try_from(ticks.checked_sub(UNIX_EPOCH_TICKS)?).ok()?;
    let wall_clock = chrono::DateTime::from_timestamp(
        since_unix / 10_000_000,
        // In 0..10_000_000 ticks, so the nanoseconds fit in a u32.
        (since_unix % 10_000_000 * 100) as u32,
    )?
    .naive_utc();
    crate::infrastructure::dos_time::dos_local_to_system_time(wall_clock)
}

/// Builds the property collection of a new object.
unsafe fn new_object_values(
    parent_id: &str,
    name: &str,
    content_type: &GUID,
    format: &GUID,
    size: Option<u64>,
) -> windows::core::Result<IPortableDeviceValues> {
    // SAFETY: COM calls.
    unsafe {
        let values: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
        let name = HSTRING::from(name);
        values.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent_id))?;
        // Depending on the device only one of them is looked at (Daina Filer's "devices where
        // folder creation fails" are of this kind), so both are set.
        values.SetStringValue(&WPD_OBJECT_NAME, &name)?;
        values.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name)?;
        values.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, content_type)?;
        values.SetGuidValue(&WPD_OBJECT_FORMAT, format)?;
        if let Some(size) = size {
            values.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size)?;
        }
        Ok(values)
    }
}

/// Turns a PWSTR from CoTaskMemAlloc into a `String` and frees it.
unsafe fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the caller passes a null-terminated string from CoTaskMemAlloc.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// MTP response code 0x2009 (`Invalid_ObjectHandle`) wrapped by the WPD MTP driver in
/// `FACILITY_ITF`. It is what a cached object ID gives once the object was deleted elsewhere
/// (measured on A208SH, #3345).
const MTP_INVALID_OBJECT_HANDLE: HRESULT = HRESULT(0x8004_2009_u32 as i32);

const fn win32(code: WIN32_ERROR) -> HRESULT {
    HRESULT((code.0 & 0xFFFF) as i32 | 0x8007_0000_u32 as i32)
}

fn is_access_denied(e: &windows::core::Error) -> bool {
    e.code() == E_ACCESSDENIED || e.code() == win32(ERROR_ACCESS_DENIED)
}

fn is_not_supported(e: &AppError) -> bool {
    matches!(e, AppError::Unsupported)
}

/// The interval a read-side call waits before redoing when the device refused the request with
/// `ERROR_BUSY` (#2759).
///
/// MTP processes only one request at a time per device, and if they overlap the device returns
/// `ERROR_BUSY` (with two sessions in the pool, a listing and a transfer can run side by side).
/// The overlap is short, so waiting and redoing gets through. An upper limit is placed on the total
/// wait — if it keeps being refused, it is returned as it is.
const BUSY_RETRY_DELAYS: [Duration; 5] = [Duration::from_millis(200); 5];

fn is_busy(e: &windows::core::Error) -> bool {
    e.code() == win32(ERROR_BUSY)
}

/// **Only read-side calls (calls whose redoing changes nothing)** are waited for with
/// [`BUSY_RETRY_DELAYS`] and redone while `ERROR_BUSY` lasts. It is not used for writes (create,
/// write, commit, rename, delete) — as the contract of the connection file systems says, retrying
/// a write is made explicit by the caller.
///
/// There are 5 call sites, and each maps its failure with [`WpdSession::read_error`] (only `open`
/// uses [`open_error`]): `WpdSession::open` (`Open`), `object` (`GetValues`), `child_ids`
/// (`EnumObjects` to `Next`), `children` (`GetValues` per item), `open_download` (`Transfer` to
/// `GetStream`). **The wiring touches COM, so a unit test cannot detect it** (if it is removed, the
/// guidance reverts to a raw `Io`). It is confirmed by the real-machine test
/// `live_busy_is_retried_or_reported`.
fn retry_busy<T>(
    what: &str,
    op: impl FnMut() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    retry_busy_with(what, &BUSY_RETRY_DELAYS, std::thread::sleep, op)
}

/// The body of [`retry_busy`] (tests replace how it waits).
fn retry_busy_with<T>(
    what: &str,
    delays: &[Duration],
    mut sleep: impl FnMut(Duration),
    mut op: impl FnMut() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let mut delays = delays.iter();
    loop {
        match op() {
            Err(e) if is_busy(&e) => match delays.next() {
                Some(&delay) => {
                    log::debug!("WPD {what}: device busy, retrying in {delay:?}");
                    sleep(delay);
                }
                None => {
                    log::warn!("WPD {what}: device still busy after retries");
                    return Err(e);
                }
            },
            other => return other,
        }
    }
}

/// The body of [`WpdSession::read_error`]. `name` is the device name.
///
/// - Occupied after the retry (`ERROR_BUSY`) → `DeviceBusy` (#2759).
/// - The device is jammed (`ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG`) →
///   `DeviceUnresponsive`, whose guidance is "unlock the device and reconnect the cable" (#3331).
///   Measured on a real device (A208SH) after a jam during a screen lock: a fresh session in a
///   fresh process, unlocking, and `WPD_COMMAND_COMMON_RESET_DEVICE` (`E_NOTIMPL`) all kept
///   returning `ERROR_DEVICE_UNREACHABLE`, and Explorer also listed the folders as empty; only a
///   replug recovered it. As `Io(NotConnected)` it only showed the raw HRESULT in a modal with
///   no way out. The pool still discards the session and reopens once
///   (`WpdProvider::is_fatal_disconnect`), so this is what comes back when the reopened session
///   fails the same way; searches and jobs still cut off the rest (`is_connection_lost`).
///   `E_WPD_DEVICE_IS_HUNG` has not been seen in a read on a real device; it is grouped here
///   because it is the driver's own "the device stopped responding", the same group as in
///   [`open_error`].
/// - The driver gave up waiting (`ERROR_SEM_TIMEOUT`) → also `DeviceUnresponsive` (#3330).
///   Measured on a real device (A208SH) while its screen was locked: a listing waited 127 s and
///   then failed with it, and the device was jammed from then on. As `Io(NotConnected)` it was the
///   raw HRESULT in a modal after a two-minute wait; the guidance "unlock the device and reconnect
///   the cable" is what the user has to do next. The pool still discards the session and reopens
///   once, as for a jam.
/// - Everything else, including a pulled cable, as [`map_hresult`] gives it.
fn read_error_of(e: windows::core::Error, name: &str) -> AppError {
    if is_busy(&e) {
        return AppError::DeviceBusy(name.to_string());
    }
    if is_jammed(e.code()) || e.code() == win32(ERROR_SEM_TIMEOUT) {
        return AppError::DeviceUnresponsive(name.to_string());
    }
    map_hresult(e)
}

/// Whether a read failed because the device is jammed rather than unplugged (#3331).
fn is_jammed(code: HRESULT) -> bool {
    code == E_WPD_DEVICE_IS_HUNG || code == win32(ERROR_DEVICE_UNREACHABLE)
}

/// Whether the HRESULT indicates a disconnection (the cable was pulled, or the device stopped
/// responding because of a lock).
fn is_disconnect(code: HRESULT) -> bool {
    code == E_WPD_DEVICE_NOT_OPEN
        || code == E_WPD_DEVICE_IS_HUNG
        || [
            ERROR_DEVICE_NOT_CONNECTED,
            ERROR_DEV_NOT_EXIST,
            ERROR_GEN_FAILURE,
            ERROR_NOT_READY,
            ERROR_SEM_TIMEOUT,
            // While the screen is locked or MTP is jammed (measured on a real machine, A208SH). It
            // does not recover until the device is unplugged and replugged, so it is put on the
            // side where the rest of a search or job is cut off (`is_connection_lost`). A read
            // maps it to `DeviceUnresponsive` before this (`read_error_of`, #3331); writes and
            // the middle of a transfer still come here.
            ERROR_DEVICE_UNREACHABLE,
        ]
        .into_iter()
        .any(|w| code == win32(w))
}

/// Converts an HRESULT that came up in the middle of I/O into an `io::Error` (a disconnection
/// becomes a kind that is picked up by the reconnect decision).
fn io_error_of(e: windows::core::Error) -> io::Error {
    let kind = if is_disconnect(e.code()) {
        ErrorKind::NotConnected
    } else if is_access_denied(&e) {
        ErrorKind::PermissionDenied
    } else {
        ErrorKind::Other
    };
    ErrorDetail::with_diagnostic("error-detail-device-failed", format!("WPD: {e}")).into_io(kind)
}

/// The system message of `e`, or the HRESULT itself (`0x80042009`) when Windows has no text for
/// the code — MTP's own codes have none, and an empty message would show to the user as
/// `Path not found: ` with nothing after it (#3348). The code is language-neutral, so it does not
/// mix English into a translated sentence.
fn message_or_code(e: &windows::core::Error) -> String {
    let message = e.message();
    if message.is_empty() {
        e.code().to_string()
    } else {
        message
    }
}

/// Maps a WPD HRESULT to [`AppError`].
///
/// - Absence (`ERROR_NOT_FOUND` / `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`, and
///   `0x80042009` MTP `Invalid_ObjectHandle`, #3345) →
///   `PathNotFound`. It is also what a stale cached ID gives, and it is the caller's signal to look
///   up again.
/// - Disconnection → `Io(NotConnected)`. It is picked up by the connection pool's "reconnect
///   exactly once" and by the "cut off the rest" decision (`is_connection_lost`) of searches and
///   jobs.
/// - Not supported (`E_NOTIMPL` / `ERROR_NOT_SUPPORTED`) → `Unsupported`.
/// - Same name exists → `AlreadyExists`, refusal → `PermissionDenied`.
pub(crate) fn map_hresult(e: windows::core::Error) -> AppError {
    let code = e.code();
    if code == MTP_INVALID_OBJECT_HANDLE
        || [ERROR_NOT_FOUND, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
            .into_iter()
            .any(|w| code == win32(w))
    {
        return AppError::PathNotFound(message_or_code(&e));
    }
    if code == E_NOTIMPL || code == win32(ERROR_NOT_SUPPORTED) {
        return AppError::Unsupported;
    }
    if [ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS]
        .into_iter()
        .any(|w| code == win32(w))
    {
        return AppError::AlreadyExists(e.message());
    }
    if is_access_denied(&e) {
        return AppError::PermissionDenied(e.message());
    }
    AppError::Io(io_error_of(e))
}

/// Turns the outcome of the opening thread of [`WpdSession::open`] into the return value
/// ([`open_error`] if it could not be opened, not connected if the thread panicked). `name` is the
/// device name.
fn finish_open<T>(
    joined: std::thread::Result<windows::core::Result<T>>,
    pnp_id: &str,
    name: &str,
) -> Result<T, AppError> {
    match joined {
        Ok(Ok(session)) => Ok(session),
        Ok(Err(e)) => {
            log::warn!("WPD: cannot open {pnp_id}: {e}");
            Err(open_error(e, name))
        }
        Err(_) => {
            log::warn!("WPD: open thread panicked: {pnp_id}");
            Err(AppError::DeviceNotConnected(name.to_string()))
        }
    }
}

/// The mapping when [`WpdSession::open`] could not open (#2760). `name` is the device name.
///
/// - Occupied or not responding (`ERROR_BUSY` / `ERROR_DEVICE_UNREACHABLE` /
///   `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT`) → `DeviceUnresponsive`. The cable is connected,
///   so it does not give the guidance "Connect it with a USB cable". A screen lock does not come
///   here (`Open` succeeds, wpd.md §7).
/// - Absence, disconnection, and other I/O errors → `DeviceNotConnected`. Returned as
///   `PathNotFound`, `try_exists` would assert "that place does not exist".
/// - Anything else, such as a refusal, stays as [`map_hresult`] gives it.
fn open_error(e: windows::core::Error, name: &str) -> AppError {
    let code = e.code();
    if code == E_WPD_DEVICE_IS_HUNG
        || [ERROR_BUSY, ERROR_DEVICE_UNREACHABLE, ERROR_SEM_TIMEOUT]
            .into_iter()
            .any(|w| code == win32(w))
    {
        return AppError::DeviceUnresponsive(name.to_string());
    }
    match map_hresult(e) {
        AppError::PathNotFound(_) | AppError::Io(_) => {
            AppError::DeviceNotConnected(name.to_string())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection_provider::is_disconnect_io_error;
    use std::time::UNIX_EPOCH;
    use windows::Win32::System::Variant::{VARENUM, VT_FILETIME, VT_I4};

    /// An empty `PROPVARIANT` of type `vt` (its value stays zero).
    fn typed(vt: VARENUM) -> PROPVARIANT {
        let mut value = PROPVARIANT::default();
        // SAFETY: writes the tag of a zeroed PROPVARIANT; no owned payload is involved.
        unsafe { (*value.Anonymous.Anonymous).vt = vt };
        value
    }

    /// Runs a call that returns `codes` in order through `retry_busy_with`, and returns the result,
    /// the number of calls, and the intervals waited.
    fn run_retry(codes: &[HRESULT]) -> (windows::core::Result<u32>, usize, Vec<Duration>) {
        let mut calls = 0usize;
        let mut slept = Vec::new();
        let result = retry_busy_with(
            "test",
            &BUSY_RETRY_DELAYS,
            |d| slept.push(d),
            || {
                let code = codes.get(calls).copied().unwrap_or(HRESULT(0));
                calls += 1;
                if code.is_err() {
                    Err(windows::core::Error::from_hresult(code))
                } else {
                    Ok(7)
                }
            },
        );
        (result, calls, slept)
    }

    /// Even if refused because it is occupied, waiting and redoing gets through (#2759).
    #[test]
    fn busy_is_retried_then_succeeds() {
        let busy = win32(ERROR_BUSY);
        let (result, calls, slept) = run_retry(&[busy, busy]);
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls, 3);
        assert_eq!(slept, BUSY_RETRY_DELAYS[..2].to_vec());
    }

    /// If it keeps being refused, it is returned as `ERROR_BUSY` at the wait limit (it does not
    /// wait forever).
    #[test]
    fn busy_gives_up_after_limit() {
        let busy = win32(ERROR_BUSY);
        let (result, calls, slept) = run_retry(&[busy; 20]);
        assert_eq!(result.unwrap_err().code(), busy);
        assert_eq!(calls, BUSY_RETRY_DELAYS.len() + 1);
        assert_eq!(slept, BUSY_RETRY_DELAYS.to_vec());
        let total: Duration = slept.iter().sum();
        assert!(total <= Duration::from_secs(1), "{total:?}");
    }

    /// A `VT_DATE` (an OLE automation date: days since 1899-12-30) holding `wall_clock`.
    fn vt_date(wall_clock: chrono::NaiveDateTime) -> PROPVARIANT {
        let ole_epoch = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .expect("the OLE epoch");
        let days = (wall_clock - ole_epoch).num_seconds() as f64 / 86_400.0;
        let mut value = typed(VT_DATE);
        // SAFETY: sets the `date` arm, which is the one `VT_DATE` selects (a plain f64).
        unsafe { (*value.Anonymous.Anonymous).Anonymous.date = days };
        value
    }

    /// A device's `VT_DATE` is its local wall clock, so the list (which shows `SystemTime` in
    /// local time) shows that same wall clock. Reading it with `PSTF_LOCAL` put it ahead by twice
    /// the UTC offset (#3062: +18 h in JST). Compared as a local wall clock so the test does not
    /// depend on the zone of the machine (testing_strategy.md, "Round trip through Local").
    #[test]
    fn vt_date_is_read_as_the_local_wall_clock() {
        let wall_clock = chrono::NaiveDate::from_ymd_opt(2026, 11, 15)
            .and_then(|d| d.and_hms_opt(9, 58, 0))
            .expect("a valid date-time");
        let time = system_time_of(&vt_date(wall_clock)).expect("a VT_DATE converts");
        let shown = chrono::DateTime::<chrono::Local>::from(time).naive_local();
        assert_eq!(shown, wall_clock);
    }

    /// A missing value or the OLE zero date (1899-12-30) has no modification time: the list
    /// shows a blank rather than 1899.
    #[test]
    fn empty_or_zero_date_is_none() {
        assert_eq!(system_time_of(&PROPVARIANT::default()), None);
        let ole_zero = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .expect("the OLE epoch");
        assert_eq!(system_time_of(&vt_date(ole_zero)), None);
    }

    /// Only a `VT_DATE` is read. A `VT_FILETIME` is an absolute UTC instant that
    /// `PropVariantToFileTime` would also convert; read as a wall clock it would be off by the
    /// UTC offset, so it is refused, as is a number.
    #[test]
    fn non_date_types_are_none() {
        assert_eq!(system_time_of(&typed(VT_I4)), None);
        let mut instant = typed(VT_FILETIME);
        // 2026-11-15 00:58:00 UTC as a FILETIME.
        let ticks: u64 = 134_076_754_800_000_000;
        // SAFETY: sets the `filetime` arm, which is the one `VT_FILETIME` selects (plain data).
        unsafe {
            (*instant.Anonymous.Anonymous).Anonymous.filetime = FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            }
        };
        assert_eq!(system_time_of(&instant), None);
    }

    /// Errors other than occupied are not redone and are returned without waiting (absence and
    /// disconnection go straight to the upper layer's decision).
    #[test]
    fn other_errors_are_not_retried() {
        for code in [
            win32(ERROR_NOT_FOUND),
            win32(ERROR_DEVICE_UNREACHABLE),
            E_WPD_DEVICE_NOT_OPEN,
            E_ACCESSDENIED,
        ] {
            let (result, calls, slept) = run_retry(&[code]);
            assert_eq!(result.unwrap_err().code(), code);
            assert_eq!(calls, 1, "{code:?}");
            assert!(slept.is_empty(), "{code:?}");
        }
    }

    /// A read that is still occupied after waiting becomes `DeviceBusy` (guidance for a transfer in
    /// progress). Anything else keeps the conventional mapping (#2759).
    #[test]
    fn busy_read_maps_to_device_busy() {
        let read = |code| read_error_of(windows::core::Error::from_hresult(code), "Pixel 8");
        let err = read(win32(ERROR_BUSY));
        assert!(
            matches!(&err, AppError::DeviceBusy(n) if n == "Pixel 8"),
            "{err:?}"
        );
        let err = read(win32(ERROR_NOT_FOUND));
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// A read on a jammed device gives the "not responding, reconnect the cable" guidance (#3331).
    /// As a disconnect it was shown as a raw HRESULT in a modal, and the pool's reopening did not
    /// help (a fresh session kept failing until a replug, on a real device). The pool still
    /// reopens once for it (`provider::tests::jammed_device_discards_the_session`).
    #[test]
    fn jammed_read_maps_to_unresponsive() {
        for code in [win32(ERROR_DEVICE_UNREACHABLE), E_WPD_DEVICE_IS_HUNG] {
            let err = read_error_of(windows::core::Error::from_hresult(code), "Pixel 8");
            assert!(
                matches!(&err, AppError::DeviceUnresponsive(n) if n == "Pixel 8"),
                "{code:?} -> {err:?}"
            );
            assert!(
                crate::domain::connection_provider::is_connection_lost(&err),
                "{code:?} -> {err:?}"
            );
        }
    }

    /// A read the driver gave up waiting for (`ERROR_SEM_TIMEOUT`, about 2 minutes on a locked
    /// phone) gives the same guidance as a jam (#3330). As a disconnect it was the raw HRESULT in a
    /// modal. It still cuts off the rest of searches and jobs, and the pool still reopens once
    /// (`provider::tests::jammed_device_discards_the_session`).
    #[test]
    fn timed_out_read_maps_to_unresponsive() {
        let err = read_error_of(
            windows::core::Error::from_hresult(win32(ERROR_SEM_TIMEOUT)),
            "Pixel 8",
        );
        assert!(
            matches!(&err, AppError::DeviceUnresponsive(n) if n == "Pixel 8"),
            "{err:?}"
        );
        assert!(
            crate::domain::connection_provider::is_connection_lost(&err),
            "{err:?}"
        );
        // A write or the middle of a transfer keeps it a disconnect.
        let err = map_hresult(windows::core::Error::from_hresult(win32(ERROR_SEM_TIMEOUT)));
        assert!(is_disconnect_io_error(&err), "{err:?}");
    }

    /// A read that fails because the cable was pulled stays a disconnect, so the pool still
    /// reopens once.
    #[test]
    fn unplugged_read_stays_a_disconnect() {
        for code in [
            win32(ERROR_DEVICE_NOT_CONNECTED),
            win32(ERROR_DEV_NOT_EXIST),
            E_WPD_DEVICE_NOT_OPEN,
        ] {
            let err = read_error_of(windows::core::Error::from_hresult(code), "Pixel 8");
            assert!(is_disconnect_io_error(&err), "{code:?} -> {err:?}");
        }
    }

    /// The HRESULTs returned when the cable is pulled are picked up by the reconnect decision
    /// (`is_disconnect_io_error`).
    #[test]
    fn unplug_maps_to_disconnect() {
        for code in [
            win32(ERROR_DEVICE_NOT_CONNECTED),
            win32(ERROR_GEN_FAILURE),
            win32(ERROR_DEVICE_UNREACHABLE),
            E_WPD_DEVICE_NOT_OPEN,
        ] {
            let err = map_hresult(windows::core::Error::from_hresult(code));
            assert!(is_disconnect_io_error(&err), "{code:?} -> {err:?}");
        }
    }

    /// Absence is `PathNotFound` (`try_exists` states "does not exist", and it is the signal to
    /// look up the cache again).
    #[test]
    fn not_found_maps_to_path_not_found() {
        let err = map_hresult(windows::core::Error::from_hresult(win32(ERROR_NOT_FOUND)));
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// A cached ID of an object deleted elsewhere answers `0x80042009` (MTP `Invalid_ObjectHandle`),
    /// and it is `PathNotFound` so that the lookup is redone (#3345).
    ///
    /// **Fails when** the mapping is dropped and it falls back to a raw `Io`, which no layer above
    /// takes as absence (F5 on a folder deleted on the phone stayed on the error).
    #[test]
    fn mtp_invalid_object_handle_is_path_not_found() {
        assert_eq!(MTP_INVALID_OBJECT_HANDLE.0 as u32, 0x8004_2009);
        let err = map_hresult(windows::core::Error::from_hresult(
            MTP_INVALID_OBJECT_HANDLE,
        ));
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// A read with a vanished handle is not taken ahead by the busy / jammed guidance (#3345).
    ///
    /// **Fails when** `read_error_of` maps `0x80042009` to anything other than `PathNotFound` —
    /// `DeviceBusy` / `DeviceUnresponsive` taking it ahead, or a raw `Io` once the mapping is
    /// dropped.
    #[test]
    fn read_of_a_vanished_handle_is_path_not_found() {
        let err = read_error_of(
            windows::core::Error::from_hresult(MTP_INVALID_OBJECT_HANDLE),
            "Pixel 8",
        );
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// Windows has no message text for `0x80042009`, so the code itself stands in, and the error
    /// shown to the user never reads `Path not found: ` with nothing after it (#3348).
    ///
    /// **Fails when** the fallback is dropped and the empty system message is passed on as it is.
    #[test]
    fn vanished_handle_message_is_not_empty() {
        let err = map_hresult(windows::core::Error::from_hresult(
            MTP_INVALID_OBJECT_HANDLE,
        ));
        assert!(
            matches!(&err, AppError::PathNotFound(m) if m.contains("0x80042009")),
            "{err:?}"
        );
    }

    /// The message is split by the reason it could not be opened (#2760). Occupied or not
    /// responding gives "is not responding", absence or disconnection gives "is not connected", and
    /// a refusal stays as it is.
    #[test]
    fn open_failure_splits_unresponsive_from_not_connected() {
        let open = |code| open_error(windows::core::Error::from_hresult(code), "Pixel 8");
        for code in [
            win32(ERROR_BUSY),
            win32(ERROR_DEVICE_UNREACHABLE),
            win32(ERROR_SEM_TIMEOUT),
            E_WPD_DEVICE_IS_HUNG,
        ] {
            let err = open(code);
            assert!(
                matches!(&err, AppError::DeviceUnresponsive(n) if n == "Pixel 8"),
                "{code:?} -> {err:?}"
            );
        }
        for code in [
            win32(ERROR_DEVICE_NOT_CONNECTED),
            win32(ERROR_DEV_NOT_EXIST),
            win32(ERROR_FILE_NOT_FOUND),
            win32(ERROR_GEN_FAILURE),
            E_WPD_DEVICE_NOT_OPEN,
        ] {
            let err = open(code);
            assert!(
                matches!(&err, AppError::DeviceNotConnected(n) if n == "Pixel 8"),
                "{code:?} -> {err:?}"
            );
        }
        let err = open(E_ACCESSDENIED);
        assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
    }

    /// The outcome of `open` goes through `open_error` (with `map_hresult` as it is, both not
    /// connected and not responding come out as `Io(NotConnected)`, and `try_exists` answers
    /// absent), and a panic becomes not connected.
    #[test]
    fn open_thread_outcome_goes_through_open_error() {
        let failed = |code| {
            finish_open::<()>(
                Ok(Err(windows::core::Error::from_hresult(code))),
                "pnp",
                "Pixel 8",
            )
        };
        let err = failed(win32(ERROR_BUSY)).unwrap_err();
        assert!(matches!(err, AppError::DeviceUnresponsive(_)), "{err:?}");
        let err = failed(win32(ERROR_FILE_NOT_FOUND)).unwrap_err();
        assert!(matches!(err, AppError::DeviceNotConnected(_)), "{err:?}");
        let err = finish_open::<()>(Err(Box::new("boom")), "pnp", "Pixel 8").unwrap_err();
        assert!(
            matches!(&err, AppError::DeviceNotConnected(n) if n == "Pixel 8"),
            "{err:?}"
        );
        assert_eq!(finish_open(Ok(Ok(7)), "pnp", "Pixel 8").unwrap(), 7);
    }

    /// A deletion that `Delete` refused per item (a `VT_ERROR` failure code) is not made a success.
    /// A `VT_ERROR` with `S_OK`, and an element that is not `VT_ERROR`, are treated as success.
    #[test]
    fn delete_item_errors_are_not_success() {
        assert_eq!(first_item_error(&[]), None);
        assert_eq!(first_item_error(&[None, Some(HRESULT(0))]), None);
        assert_eq!(
            first_item_error(&[Some(HRESULT(0)), Some(E_ACCESSDENIED)]),
            Some(E_ACCESSDENIED)
        );
    }

    /// `win32` makes the same value as `HRESULT_FROM_WIN32`.
    #[test]
    fn win32_matches_hresult_from_win32() {
        assert_eq!(win32(ERROR_NOT_FOUND).0 as u32, 0x8007_0490);
        assert_eq!(win32(ERROR_ACCESS_DENIED), E_ACCESSDENIED);
    }

    /// Even on a development machine or CI with no device, the enumeration succeeds with empty (it
    /// does not make an error).
    #[test]
    fn enumerate_succeeds_without_devices() {
        assert!(enumerate_devices().is_ok());
    }

    /// Real machine (`#[ignore]`. Connect a device and run it by hand): the opening thread and the
    /// using thread are different, and neither holds COM — under the same condition as a
    /// listing worker thread borrowing a pool session, listing, creating, writing, reading back,
    /// renaming and deleting go through.
    ///
    /// The version that took and released an STA on every call gave `E_INVALIDARG` on the root
    /// enumeration under this condition, and the test process crashed with ACCESS_VIOLATION on
    /// release (measured on a real machine, A208SH).
    /// It creates `nextfiler-live-test-<timestamp>` directly under the device's storage and
    /// deletes it at the end. Running it in parallel with other real-machine tests makes the device
    /// return `ERROR_BUSY`, so run it with `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_device_round_trip_across_threads() {
        let devices = enumerate_devices().unwrap();
        let Some(device) = devices.first().cloned() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let pnp_id = device.pnp_id.clone();
        let session = std::thread::spawn(move || WpdSession::open(&device.pnp_id, "live").unwrap())
            .join()
            .unwrap();
        let session = std::thread::spawn(move || {
            let storages = session.children(ROOT_ID).unwrap();
            assert!(!storages.is_empty(), "no storage under the device root");
            let storage = storages[0].id.clone();
            // List each folder directly under the storage, one level at a time. Items with no real
            // entity (whose name is still the ID) are not shown, and no folder stalls waiting for
            // the device's response.
            for folder in session.children(&storage).unwrap() {
                let started = std::time::Instant::now();
                let listed = match session.children(&folder.id) {
                    Ok(listed) => listed,
                    Err(e) => panic!("{} ({}): {e}", folder.name, folder.id),
                };
                eprintln!(
                    "{}: {} items in {:?}",
                    folder.name,
                    listed.len(),
                    started.elapsed()
                );
                for item in listed
                    .iter()
                    .filter(|o| o.kind != WpdObjectKind::Unreadable)
                {
                    assert_ne!(item.name, item.id, "unnamed object under {}", folder.name);
                }
            }
            // Clean up the work folder left behind by an earlier run that crashed midway.
            for leftover in session.children(&storage).unwrap() {
                if leftover.name.starts_with("nextfiler-live-test-") {
                    eprintln!("removing leftover {}", leftover.name);
                    session.delete(&leftover.id).unwrap();
                }
            }
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let folder = session
                .create_folder(&storage, &format!("nextfiler-live-test-{stamp}"))
                .unwrap();
            (session, storage, folder)
        })
        .join()
        .unwrap();
        let (session, storage, folder) = session;
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let session = std::thread::spawn(move || {
            let mut upload = session
                .begin_upload(&folder, "データ 1.bin", body.len() as u64)
                .unwrap();
            for chunk in body.chunks(upload.buffer_size()) {
                upload.write_all(chunk).unwrap();
            }
            let file = upload.commit().unwrap();
            let listed = session.children(&folder).unwrap();
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].name, "データ 1.bin");
            assert_eq!(listed[0].size, body.len() as u64);
            let mut download = session.open_download(&file).unwrap();
            let mut back = Vec::new();
            let mut buf = vec![0u8; 65536];
            loop {
                let n = download.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                back.extend_from_slice(&buf[..n]);
            }
            assert!(back == body, "read back {} bytes", back.len());
            // While a read stream is left open, a rename is refused with `ERROR_BUSY`.
            drop(download);
            match session.rename(&file, "データ 2.bin") {
                Ok(()) => assert_eq!(session.object(&file).unwrap().name, "データ 2.bin"),
                Err(e) => eprintln!("rename not supported by this device: {e}"),
            }
            let name = session.object(&file).unwrap().name;
            // Overwrite: replace an existing file of the same name through the real write route
            // (`WpdWriter`). Even on a device that does not allow same-name creation (Android), it
            // goes through because it writes under a temporary name and swaps.
            {
                use super::super::object_tree::ObjectIdCache;
                use super::super::transfer::{UploadTarget, WpdWriter};
                use crate::domain::connection_provider::SessionLease;
                use std::io::Write;
                let writer_session = WpdSession::open(&pnp_id, "live").unwrap();
                let mut writer = WpdWriter::new(
                    SessionLease::detached(writer_session),
                    UploadTarget {
                        path: std::path::PathBuf::from(format!("/x/{name}")),
                        parent_id: folder.clone(),
                        name: name.clone(),
                        replaces: Some(file.clone()),
                    },
                    Some(4),
                    std::sync::Arc::new(std::sync::Mutex::new(ObjectIdCache::default())),
                    None,
                    None,
                )
                .unwrap();
                writer.write_all(b"wxyz").unwrap();
                writer.flush().unwrap();
            }
            let after = session.children(&folder).unwrap();
            assert_eq!(after.len(), 1, "{after:?}");
            assert_eq!(after[0].name, name);
            assert_eq!(after[0].size, 4);
            session.delete(&folder).unwrap();
            // The deletion took effect on the device (not only that the call succeeded, but that it
            // is gone from the listing).
            let remaining = session.children(&storage).unwrap();
            assert!(
                remaining.iter().all(|o| o.id != folder),
                "deleted folder still listed: {remaining:?}"
            );
            session
        })
        .join()
        .unwrap();
        drop(session);
    }

    /// Real machine (`#[ignore]`): overlaps requests from two sessions to the same device (#2759).
    ///
    /// Measured on the real machine A208SH (wpd.md §10):
    ///
    /// - A listing issued right after a download started reading is refused with `ERROR_BUSY`, and
    ///   passes after waiting 200ms → it gets through by redoing.
    /// - If a download stream is left open and reading is stopped, the start of a download in
    ///   another session keeps being refused → `DeviceBusy` after the wait limit. Metadata
    ///   (`GetValues`) goes through.
    /// - Running listings side by side is not refused.
    ///
    /// It creates `nextfiler-busy-test-<timestamp>` directly under the device's storage and deletes
    /// it at the end. Run it with `--test-threads=1`.
    #[test]
    #[ignore]
    fn live_busy_is_retried_or_reported() {
        use std::time::Instant;

        let devices = enumerate_devices().unwrap();
        let Some(device) = devices.first().cloned() else {
            eprintln!("WPD device not connected; skipped");
            return;
        };
        let open = || WpdSession::open(&device.pnp_id, "live").unwrap();
        let s1 = open();
        let s2 = open();
        let storage = s1.children(ROOT_ID).unwrap()[0].id.clone();
        for leftover in s1.children(&storage).unwrap() {
            if leftover.name.starts_with("nextfiler-busy-test-") {
                s1.delete(&leftover.id).unwrap();
            }
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let folder = s1
            .create_folder(&storage, &format!("nextfiler-busy-test-{stamp}"))
            .unwrap();
        let body: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut up = s1
            .begin_upload(&folder, "data.bin", body.len() as u64)
            .unwrap();
        for chunk in body.chunks(up.buffer_size()) {
            up.write_all(chunk).unwrap();
        }
        let file = up.commit().unwrap();

        // A listing issued right after reading started gets through by waiting and redoing even if
        // refused. A session is not Sync, so it is moved to the other thread and returned.
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let reader = {
            let file = file.clone();
            std::thread::spawn(move || {
                let mut download = s1.open_download(&file).unwrap();
                let mut buf = vec![0u8; 65536];
                download.read(&mut buf).unwrap();
                opened_tx.send(()).unwrap();
                while download.read(&mut buf).unwrap() > 0 {}
                drop(download);
                s1
            })
        };
        opened_rx.recv().unwrap();
        let t = Instant::now();
        let listed = s2.children(&folder);
        let waited = t.elapsed();
        let s1 = reader.join().unwrap();
        eprintln!("children right after a download started: {waited:?}");
        assert_eq!(listed.unwrap().len(), 1);
        // That an overlap was really made (if it answered at once, the redo route was not passed).
        assert!(waited >= BUSY_RETRY_DELAYS[0], "{waited:?}");

        // With a stream whose reading has stopped, the start of a second download keeps being
        // refused and gives DeviceBusy.
        {
            let mut download = s1.open_download(&file).unwrap();
            let mut buf = vec![0u8; 65536];
            download.read(&mut buf).unwrap();
            let t = Instant::now();
            let err = s2.open_download(&file).map(|_| ()).unwrap_err();
            let waited = t.elapsed();
            eprintln!("second download with a paused one: {err:?} after {waited:?}");
            assert!(
                matches!(&err, AppError::DeviceBusy(n) if n == "live"),
                "{err:?}"
            );
            let total: Duration = BUSY_RETRY_DELAYS.iter().sum();
            assert!(waited >= total, "{waited:?}");
            assert_eq!(s2.object(&file).unwrap().name, "data.bin");
        }

        // Listings run side by side do not fail.
        let lister = {
            let storage = storage.clone();
            std::thread::spawn(move || {
                for _ in 0..200 {
                    s2.children(&storage).unwrap();
                }
            })
        };
        for _ in 0..200 {
            s1.children(&storage).unwrap();
        }
        lister.join().unwrap();

        s1.delete(&folder).unwrap();
    }

    /// Only an item whose two names are both `ERROR_NOT_FOUND` is "no real entity". If either can
    /// be obtained, it really exists (a storage has no `ORIGINAL_FILE_NAME`, only `NAME`).
    #[test]
    fn unreadable_needs_both_names_not_found() {
        let _com = mta_scope();
        // SAFETY: COM calls (a value collection that does not depend on a device).
        unsafe {
            let make = || -> IPortableDeviceValues {
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER).unwrap()
            };
            let not_found = win32(ERROR_NOT_FOUND);

            let ghost = make();
            ghost.SetErrorValue(&WPD_OBJECT_NAME, not_found).unwrap();
            ghost
                .SetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, not_found)
                .unwrap();
            ghost
                .SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)
                .unwrap();
            assert!(is_unreadable(&ghost));
            assert_eq!(to_object("oB44", &ghost).kind, WpdObjectKind::Unreadable);

            let storage = make();
            storage
                .SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from("内部共有ストレージ"))
                .unwrap();
            storage
                .SetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, not_found)
                .unwrap();
            assert!(!is_unreadable(&storage));

            let other_error = make();
            other_error
                .SetErrorValue(&WPD_OBJECT_NAME, E_ACCESSDENIED)
                .unwrap();
            other_error
                .SetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, not_found)
                .unwrap();
            assert!(!is_unreadable(&other_error));
        }
    }
}
