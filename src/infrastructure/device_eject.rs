//! Safe removal of removable drives (#1495).
//!
//! It finds the drive letter → the device node of the physical disk → an ancestor node that is
//! "removable", and requests removal with `CM_Request_Device_EjectW` (the same route as Explorer's
//! "Eject").
//!
//! **Every public function does I/O that can block (opening the volume, enumerating devices, the
//! removal request itself). Do not call them from the UI thread (background threads only).**

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVCAP_REMOVABLE, CM_DRP_CAPABILITIES, CM_Get_DevNode_Registry_PropertyW, CM_Get_Device_IDW,
    CM_Get_Parent, CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    PNP_VETO_TYPE, PNP_VetoAlreadyRemoved, PNP_VetoDevice, PNP_VetoDriver,
    PNP_VetoIllegalDeviceRequest, PNP_VetoInsufficientPower, PNP_VetoInsufficientRights,
    PNP_VetoLegacyDevice, PNP_VetoLegacyDriver, PNP_VetoNonDisableable, PNP_VetoOutstandingOpen,
    PNP_VetoPendingClose, PNP_VetoTypeUnknown, PNP_VetoWindowsApp, PNP_VetoWindowsService,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_DEVICE_CD_ROM, FILE_DEVICE_DVD, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_CDROM, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    STORAGE_DEVICE_NUMBER,
};
use windows::core::{GUID, Owned, PCWSTR};

use super::drives_root_filesystem::with_fail_critical_errors;

/// The classification of failure reasons shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EjectFailure {
    /// Some process, service or driver is using the device.
    InUse,
    /// Not a removable device (an internal disk, a network drive, a volume spanning multiple
    /// disks, etc.).
    NotRemovable,
    /// The OS or the driver refused the removal (permission, power, request not allowed).
    Rejected,
    /// Cannot be classified as any of the above.
    Other,
}

/// A failure of removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EjectError {
    pub failure: EjectFailure,
    /// The name of the device / app / service that refused (only when the OS returned one).
    pub veto_name: Option<String>,
    /// For diagnosis (a CONFIGRET value or a Win32 error). Not shown to the user.
    pub detail: String,
}

impl EjectError {
    fn new(failure: EjectFailure, detail: impl Into<String>) -> Self {
        Self {
            failure,
            veto_name: None,
            detail: detail.into(),
        }
    }
}

/// Classifies a `PNP_VETO_TYPE` value into a reason for the user (a pure function).
///
/// - The in-use family → [`EjectFailure::InUse`]: `OutstandingOpen` (an open handle remains),
///   `WindowsApp` / `WindowsService` (an app or service refused), `PendingClose` (waiting for
///   close), `Device` / `Driver` (another device or driver depends on it), `LegacyDevice` /
///   `LegacyDriver` (a legacy device or driver depends on it). In every case a retry can succeed
///   once the using side is closed.
/// - The family where the request itself does not go through → [`EjectFailure::Rejected`]:
///   `IllegalDeviceRequest`, `InsufficientPower`, `NonDisableable`, `InsufficientRights`.
/// - `Unknown`, `AlreadyRemoved` and out-of-range values → [`EjectFailure::Other`]
///   (`AlreadyRemoved` means it has already been unplugged, and there is no point showing it as a
///   failure).
#[allow(non_upper_case_globals)] // windows crate constant names (PNP_Veto*) used as patterns
pub fn veto_reason(veto_type: i32) -> EjectFailure {
    match PNP_VETO_TYPE(veto_type) {
        PNP_VetoOutstandingOpen
        | PNP_VetoWindowsApp
        | PNP_VetoWindowsService
        | PNP_VetoPendingClose
        | PNP_VetoDevice
        | PNP_VetoDriver
        | PNP_VetoLegacyDevice
        | PNP_VetoLegacyDriver => EjectFailure::InUse,
        PNP_VetoIllegalDeviceRequest
        | PNP_VetoInsufficientPower
        | PNP_VetoNonDisableable
        | PNP_VetoInsufficientRights => EjectFailure::Rejected,
        PNP_VetoTypeUnknown | PNP_VetoAlreadyRemoved => EjectFailure::Other,
        _ => EjectFailure::Other,
    }
}

/// Returns only those refuser names that are meaningful to show to the user (a pure function).
///
/// The name points to an app or service only for `WindowsApp` / `WindowsService`. When an open
/// handle remains (`OutstandingOpen`), the name is the device instance path of the volume
/// (measured: `STORAGE\Volume\_??_USBSTOR#Disk&Ven_…`), which is unreadable even if put in a
/// toast.
#[allow(non_upper_case_globals)] // windows crate constant names (PNP_Veto*) used as patterns
pub fn user_facing_veto_name(veto_type: i32, name: &str) -> Option<String> {
    match PNP_VETO_TYPE(veto_type) {
        PNP_VetoWindowsApp | PNP_VetoWindowsService if !name.is_empty() => Some(name.to_string()),
        _ => None,
    }
}

/// Extracts the drive letter (uppercase) from a drive root of the form `E:\` / `E:`.
/// A path with subfolders, UNC, the `\\?\` family and relative paths give `None` (no I/O is done).
pub fn drive_letter_of(path: &Path) -> Option<char> {
    let mut comps = path.components();
    let letter = match comps.next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(b) => b,
            _ => return None,
        },
        _ => return None,
    };
    match comps.next() {
        None | Some(Component::RootDir) => {}
        Some(_) => return None,
    }
    if comps.next().is_some() {
        return None;
    }
    Some((letter as char).to_ascii_uppercase())
}

fn open_device(path_wide: &[u16]) -> Option<Owned<HANDLE>> {
    // SAFETY: `path_wide` is NUL-terminated and stays alive during the call. The access right is 0,
    // so the media is neither read nor written, and the returned handle is entrusted to `Owned`
    // together with its ownership and closed by it (no RAII wrapper of our own is written,
    // guide 1.10).
    unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()
        .map(|handle| Owned::new(handle))
    }
}

fn device_number_of(handle: &Owned<HANDLE>) -> Option<STORAGE_DEVICE_NUMBER> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    // SAFETY: the output buffer is `number` (`#[repr(C)]`), and the size is taken from the same
    // type. It is a synchronous call (no OVERLAPPED), so the buffer is not referenced after return.
    unsafe {
        DeviceIoControl(
            **handle,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some(&mut number as *mut _ as *mut core::ffi::c_void),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()
    .map(|()| number)
}

fn wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Enumerates the device interfaces of `class_guid` and returns the DEVINST of the one that has
/// the same (DeviceType, DeviceNumber) as `target`.
fn find_devinst(class_guid: &GUID, target: &STORAGE_DEVICE_NUMBER) -> Option<u32> {
    // SAFETY: `class_guid` stays alive during the call. The returned set is entrusted to `Owned`
    // together with its ownership, and is destroyed exactly once by the `Free` of `HDEVINFO`
    // (`SetupDiDestroyDeviceInfoList`).
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(class_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .ok()
        .map(|set| Owned::new(set))
    }?;

    let mut index = 0u32;
    loop {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `iface` is an output structure with cbSize already set. When the enumeration is
        // exhausted, it exits with Err.
        if unsafe { SetupDiEnumDeviceInterfaces(*set, None, class_guid, index, &mut iface) }
            .is_err()
        {
            return None;
        }
        index += 1;

        // The first call gets the needed size (failing with ERROR_INSUFFICIENT_BUFFER is normal).
        let mut required = 0u32;
        // SAFETY: with no detail buffer and size 0, only the size is queried.
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(*set, &iface, None, 0, Some(&mut required), None)
        };
        let header = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        if (required as usize) < header {
            continue;
        }
        // To satisfy the structure's alignment (4 bytes), the buffer is allocated as u32.
        let mut buf = vec![0u32; (required as usize).div_ceil(4)];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `detail` points to an aligned buffer of at least `required` bytes, and cbSize is
        // set to the size of the structure header (the API's convention). DevicePath is
        // NUL-terminated and fits inside the buffer.
        let got = unsafe {
            (*detail).cbSize = header as u32;
            SetupDiGetDeviceInterfaceDetailW(
                *set,
                &iface,
                Some(detail),
                required,
                None,
                Some(&mut devinfo),
            )
        };
        if got.is_err() {
            continue;
        }
        // SAFETY: the call above wrote a NUL-terminated string into DevicePath. Only the head
        // pointer is taken with `addr_of!`, so as not to make an out-of-range reference into a
        // one-element array.
        let path_ptr = unsafe { core::ptr::addr_of!((*detail).DevicePath) } as *const u16;
        let Some(handle) = open_device_ptr(path_ptr) else {
            continue;
        };
        if let Some(n) = device_number_of(&handle)
            && n.DeviceType == target.DeviceType
            && n.DeviceNumber == target.DeviceNumber
        {
            return Some(devinfo.DevInst);
        }
    }
}

fn open_device_ptr(path: *const u16) -> Option<Owned<HANDLE>> {
    // SAFETY: the caller passes a valid NUL-terminated UTF-16 string.
    let len = unsafe { (0..).take_while(|&i| *path.add(i) != 0).count() };
    // SAFETY: the range whose length was just counted (the terminating NUL included).
    let slice = unsafe { core::slice::from_raw_parts(path, len + 1) };
    open_device(slice)
}

fn is_removable_node(devinst: u32) -> bool {
    let mut caps = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: `caps` is an output buffer for one u32, and its size is passed in `len`.
    let cr = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            devinst,
            CM_DRP_CAPABILITIES,
            None,
            Some(&mut caps as *mut u32 as *mut core::ffi::c_void),
            &mut len,
            0,
        )
    };
    cr == CR_SUCCESS && caps & CM_DEVCAP_REMOVABLE.0 != 0
}

fn resolve_inner(drive_root: &Path) -> Result<u32, EjectError> {
    let letter = drive_letter_of(drive_root).ok_or_else(|| {
        EjectError::new(
            EjectFailure::NotRemovable,
            format!("not a drive letter root: {}", drive_root.display()),
        )
    })?;
    if !is_local_device_drive(letter) {
        return Err(EjectError::new(
            EjectFailure::NotRemovable,
            format!("{letter}: is not a local device drive"),
        ));
    }
    let volume = wide_nul(OsStr::new(&format!("\\\\.\\{letter}:")));
    let handle = open_device(&volume).ok_or_else(|| {
        EjectError::new(
            EjectFailure::NotRemovable,
            format!("cannot open volume {letter}:"),
        )
    })?;
    let number = device_number_of(&handle).ok_or_else(|| {
        EjectError::new(
            EjectFailure::NotRemovable,
            format!("IOCTL_STORAGE_GET_DEVICE_NUMBER failed for {letter}:"),
        )
    })?;
    drop(handle);

    let optical =
        number.DeviceType == FILE_DEVICE_CD_ROM.0 || number.DeviceType == FILE_DEVICE_DVD.0;
    let mut devinst = find_devinst(&GUID_DEVINTERFACE_DISK, &number);
    if devinst.is_none() && optical {
        devinst = find_devinst(&GUID_DEVINTERFACE_CDROM, &number);
    }
    let mut node = devinst.ok_or_else(|| {
        EjectError::new(
            EjectFailure::NotRemovable,
            format!("no device node for {letter}:"),
        )
    })?;

    // Only the disk (optical) node itself and its direct parent are looked at. The "removable" flag
    // of USB sticks, UASP and card readers stands in this range. Going further up (a PCIe bridge, a
    // Thunderbolt dock, a hot-plug-capable controller) would judge an internal disk removable
    // along with its whole bus, and remove unrelated devices under it all at once.
    for depth in 0..=MAX_ANCESTOR_DEPTH {
        if is_removable_node(node) {
            return Ok(node);
        }
        if depth == MAX_ANCESTOR_DEPTH {
            break;
        }
        let mut parent = 0u32;
        // SAFETY: `parent` is an output destination for one DEVINST.
        let cr = unsafe { CM_Get_Parent(&mut parent, node, 0) };
        if cr != CR_SUCCESS {
            break;
        }
        node = parent;
    }
    Err(EjectError::new(
        EjectFailure::NotRemovable,
        format!("no removable node near the disk of {letter}:"),
    ))
}

/// How many levels up from the disk node to look for "removable" (0 = the disk itself only).
const MAX_ANCESTOR_DEPTH: u32 = 1;

/// The values of `GetDriveTypeW` (in the windows crate they sit under the
/// `Win32_System_WindowsProgramming` feature, and the feature is not added for three constants.
/// Handled the same as `DRIVE_REMOTE` in `network_path.rs`).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;

/// Whether it is a kind of drive that can be a target of removal (`GetDriveTypeW`).
///
/// Network (assigned drives), RAM disks and unknown are out of scope. If they are not dropped here
/// first, `\\.\X:` is opened for an assigned drive, and the decision thread stalls waiting for the
/// NAS to respond.
fn is_local_device_drive(letter: char) -> bool {
    let root = wide_nul(OsStr::new(&format!("{letter}:\\")));
    // SAFETY: `root` is NUL-terminated and stays alive during the call.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM)
}

/// Finds, from a drive root (`E:\`), the DEVINST that is the target of the removal request.
///
/// An internal disk or a volume spanning multiple disks is `NotRemovable`.
/// **I/O that can block. Do not call it from the UI thread (background threads only).**
pub fn resolve_eject_target(drive_root: &Path) -> Result<u32, EjectError> {
    with_fail_critical_errors(|| resolve_inner(drive_root))
}

/// Whether the drive can be removed, i.e. whether `resolve_eject_target` succeeds.
///
/// **I/O that can block. Do not call it from the UI thread (background threads only).**
pub fn is_ejectable(drive_root: &Path) -> bool {
    resolve_eject_target(drive_root).is_ok()
}

/// The device a removal was started for, pinned by its device instance ID (#3061).
///
/// A removal re-resolves the drive letter on every attempt (a refusal for being in use is retried),
/// so if the device were pulled out and another one took over the letter in between, the request
/// would go to the other device while the toast names the first one. Two things are pinned:
///
/// - the device instance ID (`USBSTOR\Disk&Ven_…\<serial>&0`), rather than the `DEVINST`, because
///   a `DEVINST` value can be reused by a node that appears later;
/// - the volume GUID name (`\\?\Volume{…}\`), because the instance ID of a device without a
///   serial number is derived from the port, so the same model swapped in on the same port has
///   the same ID. The mount manager gives each volume its own GUID, so the swap shows there.
///
/// Both are required: when either cannot be read, the identity cannot be confirmed and nothing is
/// requested (two failed lookups are not evidence of the same device). What remains
/// indistinguishable is a byte-identical clone (same model, no serial, same volume) swapped in on
/// the same port within the few seconds of a removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EjectTarget {
    device_id: String,
    volume: String,
}

/// The device instance ID of `devinst`. `None` if it cannot be obtained (the node is gone).
fn device_id_of(devinst: u32) -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` stays alive during the call and its length is passed from the slice.
    let cr = unsafe { CM_Get_Device_IDW(devinst, &mut buf, 0) };
    if cr != CR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|id| !id.is_empty())
}

/// The volume GUID name of the volume mounted at `drive_root` (`E:\`). `None` if it has none.
fn volume_name_of(drive_root: &Path) -> Option<String> {
    let root = wide_nul(drive_root.as_os_str());
    let mut buf = [0u16; 64];
    // SAFETY: `root` is NUL-terminated UTF-16 and `buf` fits the documented `\\?\Volume{GUID}\`
    // (49 characters + NUL).
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut buf) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|v| !v.is_empty())
}

/// The identity of what `drive_root` points to now, given its resolved node. `None` when either the
/// instance ID or the volume GUID name cannot be read — the identity is then unconfirmed.
fn identify(drive_root: &Path, devinst: u32) -> Option<EjectTarget> {
    Some(EjectTarget {
        device_id: device_id_of(devinst)?,
        volume: volume_name_of(drive_root)?,
    })
}

/// Resolves the device that `drive_root` is on now and pins it for [`request_eject`]. Fails
/// (`EjectFailure::Other`) when its identity cannot be read, so that nothing is requested for a
/// device that later checks could not tell apart.
///
/// **I/O that can block. Do not call it from the UI thread (background threads only).**
pub fn pin_eject_target(drive_root: &Path) -> Result<EjectTarget, EjectError> {
    with_fail_critical_errors(|| {
        let devinst = resolve_inner(drive_root)?;
        identify(drive_root, devinst).ok_or_else(|| {
            EjectError::new(
                EjectFailure::Other,
                format!(
                    "the identity of node {devinst} cannot be read (instance ID or volume GUID name)"
                ),
            )
        })
    })
}

/// Whether `drive_root` still points to the pinned device and volume (#3061). `false` when it
/// cannot be resolved any more.
///
/// **I/O that can block. Do not call it from the UI thread (background threads only).**
pub fn still_points_to(drive_root: &Path, pinned: &EjectTarget) -> bool {
    with_fail_critical_errors(|| {
        resolve_inner(drive_root).is_ok_and(|devinst| {
            check_same_target(pinned, identify(drive_root, devinst).as_ref()).is_ok()
        })
    })
}

/// Whether what the letter points to now (`current`) is still the pinned device and volume. Pure.
/// `current` is `None` when its identity could not be read, which never counts as a match.
fn check_same_target(
    pinned: &EjectTarget,
    current: Option<&EjectTarget>,
) -> Result<(), EjectError> {
    match current {
        Some(now)
            if now.device_id.eq_ignore_ascii_case(&pinned.device_id)
                && now.volume.eq_ignore_ascii_case(&pinned.volume) =>
        {
            Ok(())
        }
        _ => Err(EjectError::new(
            EjectFailure::Other,
            format!("the drive letter no longer points to the pinned {pinned:?} (now {current:?})"),
        )),
    }
}

/// Requests removal of the drive, **only if it is still the pinned device** (otherwise
/// `EjectFailure::Other` without a request). If refused, for example because it is in use, `Err`
/// with the reason.
///
/// **Blocks synchronously (waiting for the driver's response). Do not call it from the UI thread
/// (background threads only).**
pub fn request_eject(drive_root: &Path, pinned: &EjectTarget) -> Result<(), EjectError> {
    with_fail_critical_errors(|| {
        let devinst = resolve_inner(drive_root)?;
        check_same_target(pinned, identify(drive_root, devinst).as_ref())?;
        let mut veto_type = PNP_VetoTypeUnknown;
        let mut name_buf = [0u16; 260];
        // SAFETY: `veto_type` and `name_buf` stay alive during the call, and the buffer length is
        // passed from the slice.
        let cr = unsafe {
            CM_Request_Device_EjectW(devinst, Some(&mut veto_type), Some(&mut name_buf), 0)
        };
        // A refusal is also returned as the return value `CR_REMOVE_VETOED`. Deciding the failure
        // from the return value alone would throw away the kind of refusal and the name of the
        // other party, and the retry for in-use would stop working, so the refusal information is
        // looked at first.
        if veto_type == PNP_VetoTypeUnknown {
            if cr == CR_SUCCESS {
                return Ok(());
            }
            return Err(EjectError::new(
                EjectFailure::Other,
                format!("CM_Request_Device_EjectW failed: CONFIGRET={}", cr.0),
            ));
        }
        let len = name_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_buf.len());
        let name = String::from_utf16_lossy(&name_buf[..len]);
        Err(EjectError {
            failure: veto_reason(veto_type.0),
            veto_name: user_facing_veto_name(veto_type.0, &name),
            detail: format!(
                "veto type {} (CONFIGRET={}, veto name {name:?})",
                veto_type.0, cr.0
            ),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(device_id: &str, volume: &str) -> EjectTarget {
        EjectTarget {
            device_id: device_id.to_string(),
            volume: volume.to_string(),
        }
    }

    /// A request goes only to the device and volume the removal was started for (#3061). Another
    /// device on the letter, the same model swapped in on the same port (same instance ID, another
    /// volume), and an identity that could not be read (`None`: the node is gone, or its instance
    /// ID or volume GUID name failed to read) are all refused without a request.
    #[test]
    fn check_same_target_accepts_only_the_pinned_device_and_volume() {
        let vol_a = r"\\?\Volume{aaaa}\";
        let pinned = target(r"USBSTOR\DISK&VEN_X\5&1&0", vol_a);
        let fails = |now: Option<&EjectTarget>| {
            check_same_target(&pinned, now).map_err(|e| e.failure) == Err(EjectFailure::Other)
        };
        assert!(check_same_target(&pinned, Some(&pinned)).is_ok());
        assert!(
            check_same_target(
                &pinned,
                Some(&target(r"usbstor\disk&ven_x\5&1&0", r"\\?\volume{AAAA}\"))
            )
            .is_ok(),
            "IDs and volume names are compared case-insensitively"
        );
        assert!(
            fails(Some(&target(r"USBSTOR\DISK&VEN_Y\9&0", vol_a))),
            "another device"
        );
        assert!(
            fails(Some(&target(
                r"USBSTOR\DISK&VEN_X\5&1&0",
                r"\\?\Volume{bbbb}\"
            ))),
            "same port-derived instance ID, another volume"
        );
        assert!(fails(None), "an unreadable identity is not a match");
    }

    #[test]
    fn veto_reason_maps_outstanding_open_to_in_use() {
        assert_eq!(veto_reason(PNP_VetoOutstandingOpen.0), EjectFailure::InUse);
    }

    #[test]
    fn veto_reason_maps_unknown_to_other() {
        assert_eq!(veto_reason(PNP_VetoTypeUnknown.0), EjectFailure::Other);
    }

    #[test]
    fn veto_reason_classifies_every_known_value() {
        let table = [
            (PNP_VetoTypeUnknown, EjectFailure::Other),
            (PNP_VetoLegacyDevice, EjectFailure::InUse),
            (PNP_VetoPendingClose, EjectFailure::InUse),
            (PNP_VetoWindowsApp, EjectFailure::InUse),
            (PNP_VetoWindowsService, EjectFailure::InUse),
            (PNP_VetoOutstandingOpen, EjectFailure::InUse),
            (PNP_VetoDevice, EjectFailure::InUse),
            (PNP_VetoDriver, EjectFailure::InUse),
            (PNP_VetoIllegalDeviceRequest, EjectFailure::Rejected),
            (PNP_VetoInsufficientPower, EjectFailure::Rejected),
            (PNP_VetoNonDisableable, EjectFailure::Rejected),
            (PNP_VetoLegacyDriver, EjectFailure::InUse),
            (PNP_VetoInsufficientRights, EjectFailure::Rejected),
            (PNP_VetoAlreadyRemoved, EjectFailure::Other),
        ];
        // Covers 0..=13 without a gap (detects a miss in the table).
        let mut seen: Vec<i32> = table.iter().map(|(v, _)| v.0).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..=13).collect::<Vec<_>>());
        for (v, expected) in table {
            assert_eq!(veto_reason(v.0), expected, "veto type {}", v.0);
        }
        // Even an out-of-range value gives Other without a panic.
        assert_eq!(veto_reason(-1), EjectFailure::Other);
        assert_eq!(veto_reason(999), EjectFailure::Other);
    }

    /// The refuser's name is shown to the user only when it points to an app or service. The name
    /// of a refusal caused by an open handle is the device path of the volume, which is unreadable
    /// even if put in a toast (observed on a real machine).
    #[test]
    fn veto_name_is_shown_only_for_apps_and_services() {
        assert_eq!(
            user_facing_veto_name(PNP_VetoWindowsApp.0, "notepad.exe"),
            Some("notepad.exe".to_string())
        );
        assert_eq!(
            user_facing_veto_name(PNP_VetoWindowsService.0, "SysMain"),
            Some("SysMain".to_string())
        );
        assert_eq!(
            user_facing_veto_name(
                PNP_VetoOutstandingOpen.0,
                r"STORAGE\Volume\_??_USBSTOR#Disk&Ven_ELECOM"
            ),
            None
        );
        assert_eq!(user_facing_veto_name(PNP_VetoWindowsApp.0, ""), None);
    }

    #[test]
    fn drive_letter_of_accepts_only_drive_roots() {
        assert_eq!(drive_letter_of(Path::new(r"E:\")), Some('E'));
        assert_eq!(drive_letter_of(Path::new(r"e:\")), Some('E'));
        assert_eq!(drive_letter_of(Path::new("E:")), Some('E'));
        assert_eq!(drive_letter_of(Path::new(r"E:\sub")), None);
        assert_eq!(drive_letter_of(Path::new(r"\\server\share\")), None);
        assert_eq!(drive_letter_of(Path::new(r"\\?\E:\")), None);
        assert_eq!(drive_letter_of(Path::new("relative")), None);
        assert_eq!(drive_letter_of(Path::new("")), None);
    }

    #[test]
    fn non_drive_letter_paths_are_not_removable() {
        for p in [r"\\server\share\", r"E:\sub", "relative"] {
            let err = resolve_eject_target(Path::new(p)).unwrap_err();
            assert_eq!(err.failure, EjectFailure::NotRemovable, "{p}");
            assert!(!is_ejectable(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn system_drive_is_not_ejectable() {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let root = format!("{drive}\\");
        assert!(!is_ejectable(Path::new(&root)), "{root}");
    }
}
