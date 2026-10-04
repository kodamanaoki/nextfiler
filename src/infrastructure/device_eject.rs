//! リムーバブルドライブの安全な取り外し（#1495）。
//!
//! ドライブ文字 → 物理ディスクのデバイスノード → 「取り外し可能」な祖先ノードを求め、
//! `CM_Request_Device_EjectW` で取り外しを要求する（エクスプローラーの「取り出し」と同じ経路）。
//!
//! **どの公開関数もブロックしうる I/O をする（ボリュームのオープン、デバイス列挙、
//! 取り外し要求そのもの）。UI スレッドから呼ばないこと（背景スレッド専用）。**

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVCAP_REMOVABLE, CM_DRP_CAPABILITIES, CM_Get_DevNode_Registry_PropertyW, CM_Get_Parent,
    CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    PNP_VETO_TYPE, PNP_VetoAlreadyRemoved, PNP_VetoDevice, PNP_VetoDriver,
    PNP_VetoIllegalDeviceRequest, PNP_VetoInsufficientPower, PNP_VetoInsufficientRights,
    PNP_VetoLegacyDevice, PNP_VetoLegacyDriver, PNP_VetoNonDisableable, PNP_VetoOutstandingOpen,
    PNP_VetoPendingClose, PNP_VetoTypeUnknown, PNP_VetoWindowsApp, PNP_VetoWindowsService,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_DEVICE_CD_ROM, FILE_DEVICE_DVD, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDriveTypeW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_CDROM, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    STORAGE_DEVICE_NUMBER,
};
use windows::core::{GUID, PCWSTR};

use super::drives_root_filesystem::with_fail_critical_errors;

/// 利用者へ出す失敗理由の分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EjectFailure {
    /// どこかのプロセス・サービス・ドライバーがデバイスを使用中。
    InUse,
    /// 取り外し可能なデバイスではない（内蔵ディスク、ネットワーク、複数ディスクにまたがる等）。
    NotRemovable,
    /// OS またはドライバーが取り外しを拒否した（権限・電源・要求不可）。
    Rejected,
    /// 上のどれにも分類できない。
    Other,
}

/// 取り外しの失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EjectError {
    pub failure: EjectFailure,
    /// 拒否したデバイス / アプリ / サービスの名前（OS が返した場合のみ）。
    pub veto_name: Option<String>,
    /// 診断用（CONFIGRET 値や Win32 エラー）。利用者には出さない。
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

/// `PNP_VETO_TYPE` の値を利用者向けの理由へ分類する（純粋関数）。
///
/// - 使用中系 → [`EjectFailure::InUse`]: `OutstandingOpen`（開かれたハンドルが残っている）、
///   `WindowsApp` / `WindowsService`（アプリ・サービスが拒否）、`PendingClose`（クローズ待ち）、
///   `Device` / `Driver`（別デバイス・ドライバーが依存）、`LegacyDevice` / `LegacyDriver`
///   （従来型デバイス・ドライバーが依存）。いずれも使用側を閉じれば再試行で通りうる。
/// - 要求そのものが通らない系 → [`EjectFailure::Rejected`]: `IllegalDeviceRequest`、
///   `InsufficientPower`、`NonDisableable`、`InsufficientRights`。
/// - `Unknown`・`AlreadyRemoved`・範囲外の値 → [`EjectFailure::Other`]
///   （`AlreadyRemoved` は既に抜かれており、失敗として見せる意味が無い）。
#[allow(non_upper_case_globals)] // windows crate の定数名（PNP_Veto*）をそのまま pattern に使う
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

/// 拒否元の名前のうち、利用者へ見せる意味があるものだけを返す（純粋関数）。
///
/// 名前がアプリ・サービスを指すのは `WindowsApp` / `WindowsService` のときだけ。開いた
/// ハンドルが残っている（`OutstandingOpen`）ときの名前はボリュームのデバイスインスタンス
/// パス（実測: `STORAGE\Volume\_??_USBSTOR#Disk&Ven_…`）で、トーストに出しても読めない。
#[allow(non_upper_case_globals)] // windows crate の定数名（PNP_Veto*）をそのまま pattern に使う
pub fn user_facing_veto_name(veto_type: i32, name: &str) -> Option<String> {
    match PNP_VETO_TYPE(veto_type) {
        PNP_VetoWindowsApp | PNP_VetoWindowsService if !name.is_empty() => Some(name.to_string()),
        _ => None,
    }
}

/// `E:\` / `E:` 形式のドライブルートからドライブ文字（大文字）を取り出す。
/// サブフォルダー付き、UNC、`\\?\` 系、相対パスは `None`（I/O はしない）。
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

/// 閉じ忘れを防ぐハンドルの RAII。
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` は `CreateFileW` が返した有効なハンドルで、ここで一度だけ閉じる。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_device(path_wide: &[u16]) -> Option<OwnedHandle> {
    // SAFETY: `path_wide` は NUL 終端済みで、呼び出し中は生存する。アクセス権 0 なので
    // メディアの読み書きはせず、ハンドルは `OwnedHandle` が閉じる。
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
    }
    .ok()
    .map(OwnedHandle)
}

fn device_number_of(handle: &OwnedHandle) -> Option<STORAGE_DEVICE_NUMBER> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    // SAFETY: 出力バッファは `number`（`#[repr(C)]`）で、サイズも同じ型から取る。
    // 同期呼び出し（OVERLAPPED 無し）なので戻り後にバッファは参照されない。
    unsafe {
        DeviceIoControl(
            handle.0,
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

/// `HDEVINFO` を必ず破棄する RAII。
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        // SAFETY: `SetupDiGetClassDevsW` が返した有効なセットで、ここで一度だけ破棄する。
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// `class_guid` のデバイスインターフェースを列挙し、`target` と同じ
/// （DeviceType, DeviceNumber）を持つものの DEVINST を返す。
fn find_devinst(class_guid: &GUID, target: &STORAGE_DEVICE_NUMBER) -> Option<u32> {
    // SAFETY: `class_guid` は呼び出し中生存する。戻りは `DeviceInfoSet` が破棄する。
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(class_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .ok()
    .map(DeviceInfoSet)?;

    let mut index = 0u32;
    loop {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `iface` は cbSize を設定済みの出力構造体。列挙し尽くすと Err で抜ける。
        if unsafe { SetupDiEnumDeviceInterfaces(set.0, None, class_guid, index, &mut iface) }
            .is_err()
        {
            return None;
        }
        index += 1;

        // 1 回目は必要サイズ取得（ERROR_INSUFFICIENT_BUFFER で失敗するのが正常）。
        let mut required = 0u32;
        // SAFETY: 詳細バッファ無し・サイズ 0 でサイズだけ問い合わせる。
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(set.0, &iface, None, 0, Some(&mut required), None)
        };
        let header = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        if (required as usize) < header {
            continue;
        }
        // 構造体の整列（4 バイト）を満たすため u32 のバッファで確保する。
        let mut buf = vec![0u32; (required as usize).div_ceil(4)];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `detail` は `required` バイト以上の整列済みバッファを指し、cbSize には
        // 構造体ヘッダーのサイズ（API の規約）を設定する。DevicePath は NUL 終端で
        // バッファ内に収まる。
        let got = unsafe {
            (*detail).cbSize = header as u32;
            SetupDiGetDeviceInterfaceDetailW(
                set.0,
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
        // SAFETY: 上の呼び出しが DevicePath に NUL 終端文字列を書いた。`addr_of!` で
        // 1 要素配列の範囲外参照にならないよう先頭ポインタだけ取る。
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

fn open_device_ptr(path: *const u16) -> Option<OwnedHandle> {
    // SAFETY: 呼び出し元が NUL 終端の有効な UTF-16 文字列を渡す。
    let len = unsafe { (0..).take_while(|&i| *path.add(i) != 0).count() };
    // SAFETY: 直前に長さを数えた範囲（終端 NUL を含む）。
    let slice = unsafe { core::slice::from_raw_parts(path, len + 1) };
    open_device(slice)
}

fn is_removable_node(devinst: u32) -> bool {
    let mut caps = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: `caps` は u32 一つ分の出力バッファで、`len` にそのサイズを渡している。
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

    // 見るのはディスク（光学）ノード自身とその直接の親まで。USB メモリ・UASP・カードリーダーの
    // 「取り外し可能」はこの範囲に立つ。さらに上（PCIe ブリッジ・Thunderbolt ドック・
    // ホットプラグ対応コントローラー）まで辿ると、内蔵ディスクがバスごと取り外し可能と判定され、
    // 配下の無関係なデバイスまでまとめて外してしまう。
    for depth in 0..=MAX_ANCESTOR_DEPTH {
        if is_removable_node(node) {
            return Ok(node);
        }
        if depth == MAX_ANCESTOR_DEPTH {
            break;
        }
        let mut parent = 0u32;
        // SAFETY: `parent` は DEVINST 一つ分の出力先。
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

/// 「取り外し可能」を探すのはディスクノードから何段上までか（0 = ディスク自身のみ）。
const MAX_ANCESTOR_DEPTH: u32 = 1;

/// `GetDriveTypeW` の値（windows crate では `Win32_System_WindowsProgramming` feature の下にあり、
/// 3 定数のために feature を足さない。`network_path.rs` の `DRIVE_REMOTE` と同じ扱い）。
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;

/// 取り外しの対象になりうる種類のドライブか（`GetDriveTypeW`）。
///
/// ネットワーク（割り当てドライブ）・RAM ディスク・不明は対象外。ここで先に落とさないと、
/// 割り当てドライブに対して `\\.\X:` を開きに行き、NAS の応答待ちで判定スレッドが止まる。
fn is_local_device_drive(letter: char) -> bool {
    let root = wide_nul(OsStr::new(&format!("{letter}:\\")));
    // SAFETY: `root` は NUL 終端済みで呼び出し中生存する。
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM)
}

/// ドライブルート（`E:\`）から、取り外し要求の対象となる DEVINST を求める。
///
/// 内蔵ディスクや複数ディスクにまたがるボリュームは `NotRemovable`。
/// **ブロックしうる I/O。UI スレッドから呼ばない（背景スレッド専用）。**
pub fn resolve_eject_target(drive_root: &Path) -> Result<u32, EjectError> {
    with_fail_critical_errors(|| resolve_inner(drive_root))
}

/// 取り外せるドライブか。`resolve_eject_target` が成功するか。
///
/// **ブロックしうる I/O。UI スレッドから呼ばない（背景スレッド専用）。**
pub fn is_ejectable(drive_root: &Path) -> bool {
    resolve_eject_target(drive_root).is_ok()
}

/// ドライブの取り外しを要求する。使用中などで拒否されたら理由つきで `Err`。
///
/// **同期でブロックする（ドライバーの応答待ち）。UI スレッドから呼ばない（背景スレッド専用）。**
pub fn request_eject(drive_root: &Path) -> Result<(), EjectError> {
    with_fail_critical_errors(|| {
        let devinst = resolve_inner(drive_root)?;
        let mut veto_type = PNP_VetoTypeUnknown;
        let mut name_buf = [0u16; 260];
        // SAFETY: `veto_type` と `name_buf` は呼び出し中生存し、バッファ長はスライスから
        // 渡される。
        let cr = unsafe {
            CM_Request_Device_EjectW(devinst, Some(&mut veto_type), Some(&mut name_buf), 0)
        };
        // 拒否は `CR_REMOVE_VETOED` の戻り値でも返る。戻り値だけで失敗を決めると拒否の種類と
        // 相手の名前を捨て、使用中の再試行も効かなくなるので、拒否情報を先に見る。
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
        // 0..=13 を欠け無く網羅していること（表の取りこぼしを検出する）。
        let mut seen: Vec<i32> = table.iter().map(|(v, _)| v.0).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..=13).collect::<Vec<_>>());
        for (v, expected) in table {
            assert_eq!(veto_reason(v.0), expected, "veto type {}", v.0);
        }
        // 範囲外の値でも panic せず Other。
        assert_eq!(veto_reason(-1), EjectFailure::Other);
        assert_eq!(veto_reason(999), EjectFailure::Other);
    }

    /// 拒否元の名前は、アプリ・サービスを指すときだけ利用者へ見せる。開いたハンドルによる
    /// 拒否の名前はボリュームのデバイスパスで、トーストに出しても読めない（実機で観測）。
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
