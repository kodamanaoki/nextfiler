//! WPD COM API の薄い層（#1401）。
//!
//! デバイス列挙（`IPortableDeviceManager`）と、開いたデバイス 1 本ぶんの操作
//! （[`WpdSession`]）を、`String` と [`WpdObject`] だけで受け渡す関数へ包む。COM の型は
//! このファイルの外へ出さない。
//!
//! # アパートメントと `Send`
//!
//! ジョブスレッド・UI スレッドとも STA（`ComScope` / `OleInitialize`）で、接続プールの
//! セッションはスレッドをまたいで貸し出される。デバイスは **`PortableDeviceFTM`**
//! （free-threaded marshaler を集約した実装）で生成する。FTM のオブジェクトはどのアパートメント
//! からでもプロキシ無しで直接呼べ、そこから得た `IPortableDeviceContent` 等も同じ
//! 自由スレッドの実体なので、[`WpdSession`] を別スレッドへ渡してよい（`unsafe impl Send`）。
//! `PortableDevice`（アパートメント・スレッドの既定の実装）で生成すると、作ったアパートメント
//! 以外からの呼び出しが `RPC_E_WRONG_THREAD` になる。
//!
//! 呼び出し側スレッドが COM 未初期化のこともある（テストスレッド・tokio のワーカー）ので、
//! 公開関数は入口で [`ComScope`] を取る（既に初期化済みなら参照カウントを積むだけ）。

use super::object_tree::{ObjectSource, ROOT_ID, WpdObject, WpdObjectKind};
use crate::domain::error::AppError;
use crate::infrastructure::com_scope::ComScope;
use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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
    ERROR_DEV_NOT_EXIST, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_GEN_FAILURE, ERROR_NOT_FOUND, ERROR_NOT_READY, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND,
    ERROR_SEM_TIMEOUT, FILETIME, GENERIC_READ, GENERIC_WRITE, PROPERTYKEY, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToFileTime};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IStream, STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{PSTF_LOCAL, VT_LPWSTR};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR};

/// 接続中のデバイス 1 台（列挙結果）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeviceInfo {
    /// PnP デバイス ID（`\\?\usb#vid_…#{6ac27878-…}`）。`IPortableDevice::Open` へ渡す。
    pub pnp_id: String,
    /// 利用者向けの名前（「Pixel 8」等）。取れなければ空。
    pub friendly_name: String,
}

/// 接続中の WPD デバイスを列挙する。
///
/// `RefreshDeviceList` を毎回呼ぶ——マネージャーは生成時点の一覧をキャッシュしており、
/// 呼ばないと抜き差しが反映されない。列挙は OS 内のデバイス一覧を引くだけで、デバイスとは
/// 通信しない（UI スレッドから呼んでも端末の応答を待たない）。
pub(crate) fn enumerate_devices() -> Result<Vec<DeviceInfo>, AppError> {
    let _com = ComScope::new();
    // SAFETY: COM 呼び出し。返された PWSTR は CoTaskMemAlloc 由来で、ここで解放する。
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

/// `GetDeviceFriendlyName` は 2 回呼び（長さ → 本体）の形。
unsafe fn friendly_name(manager: &IPortableDeviceManager, pnp_id: &str) -> Option<String> {
    let id = HSTRING::from(pnp_id);
    let mut len = 0u32;
    // SAFETY: 長さの問い合わせ（バッファ null）→ 確保したバッファへの書き込み。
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

/// 開いたデバイス 1 本。接続プールのセッションになる。
pub(crate) struct WpdSession {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
}

// SAFETY: デバイスは `PortableDeviceFTM` で生成しており、そこから得たインターフェースは
// free-threaded marshaler を集約した実体なので、どのアパートメントからも直接呼べる
// （モジュール doc）。プールは 1 セッションを同時に 1 スレッドへしか貸さない。
unsafe impl Send for WpdSession {}

impl Drop for WpdSession {
    fn drop(&mut self) {
        // プールの破棄やジョブの後始末で、COM 未初期化のスレッドで落ちることもある。
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。閉じ損ねても参照解放で閉じるので結果は見ない。
        unsafe {
            let _ = self.device.Close();
        }
    }
}

impl WpdSession {
    /// `pnp_id` のデバイスを開く。読み書きで開けなければ読み取り専用で開き直す
    /// （PTP のカメラ等、書き込みアクセスを拒むデバイスがある）。
    pub(crate) fn open(pnp_id: &str) -> Result<Self, AppError> {
        let _com = ComScope::new();
        let id = HSTRING::from(pnp_id);
        match Self::open_with(&id, GENERIC_READ.0 | GENERIC_WRITE.0) {
            Err(e) if is_access_denied(&e) => Self::open_with(&id, GENERIC_READ.0),
            other => other,
        }
        .map_err(map_hresult)
    }

    fn open_with(id: &HSTRING, access: u32) -> windows::core::Result<Self> {
        // SAFETY: COM 呼び出し。
        unsafe {
            let info: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
            info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("NextFiler"))?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
            // 既定の匿名レベルだとドライバーが呼び出し元を識別できず、一部の操作を拒む。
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
            })
        }
    }

    /// `object_id` の 1 オブジェクトのメタデータを引く。
    pub(crate) fn object(&self, object_id: &str) -> Result<WpdObject, AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。
        unsafe {
            let keys = metadata_keys().map_err(map_hresult)?;
            let values = self
                .properties
                .GetValues(&HSTRING::from(object_id), &keys)
                .map_err(map_hresult)?;
            Ok(to_object(object_id, &values))
        }
    }

    /// `parent_id` 直下の子オブジェクトの ID を列挙する。
    fn child_ids(&self, parent_id: &str) -> Result<Vec<String>, AppError> {
        // SAFETY: COM 呼び出し。`Next` が返した PWSTR は CoTaskMemAlloc 由来で、ここで解放する。
        unsafe {
            let ids: IEnumPortableDeviceObjectIDs = self
                .content
                .EnumObjects(0, &HSTRING::from(parent_id), None)
                .map_err(map_hresult)?;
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
                    return Err(map_hresult(hr.into()));
                }
                // S_FALSE（要求より少ない）か 0 件で終わり。
                if hr != HRESULT(0) || fetched == 0 {
                    break;
                }
            }
            Ok(out)
        }
    }

    /// `parent_id` 配下にフォルダーを作り、新しいオブジェクト ID を返す。
    pub(crate) fn create_folder(&self, parent_id: &str, name: &str) -> Result<String, AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。返された ID は CoTaskMemAlloc 由来で、ここで解放する。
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

    /// `parent_id` 配下へ `size` バイトのファイルを書き込むストリームを開く。
    ///
    /// WPD はオブジェクトの作成時にサイズの申告を要する（MTP の SendObjectInfo）。データは
    /// 返したストリームへ書き、[`WpdUpload::commit`] で確定する。確定せずに捨てると
    /// オブジェクトは作られない。
    pub(crate) fn begin_upload(
        &self,
        parent_id: &str,
        name: &str,
        size: u64,
    ) -> Result<WpdUpload, AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。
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
                AppError::Io(io::Error::other("WPD did not return an upload stream"))
            })?;
            Ok(WpdUpload {
                stream,
                buffer_size: optimal.clamp(4096, 1 << 20) as usize,
            })
        }
    }

    /// `object_id` の既定リソース（ファイルの中身）を読むストリームを開く。
    pub(crate) fn open_download(&self, object_id: &str) -> Result<WpdDownload, AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。
        unsafe {
            let resources = self.content.Transfer().map_err(map_hresult)?;
            let mut stream: Option<IStream> = None;
            let mut optimal = 0u32;
            resources
                .GetStream(
                    &HSTRING::from(object_id),
                    &WPD_RESOURCE_DEFAULT,
                    STGM_READ.0,
                    &mut optimal,
                    &mut stream,
                )
                .map_err(map_hresult)?;
            let stream = stream.ok_or_else(|| {
                AppError::Io(io::Error::other("WPD did not return a download stream"))
            })?;
            Ok(WpdDownload { stream })
        }
    }

    /// `object_id` を（配下ごと）削除する。再帰削除を受け付けないデバイスでは、配下を先に
    /// 1 件ずつ消してから自身を消す。
    pub(crate) fn delete(&self, object_id: &str) -> Result<(), AppError> {
        let _com = ComScope::new();
        match self.delete_with(object_id, true) {
            Err(e) if is_not_supported(&e) => self.delete_bottom_up(object_id),
            other => other,
        }
    }

    /// `object_id` 1 つだけを消す（子があればデバイスが拒む）。空フォルダーの削除用。
    pub(crate) fn delete_single(&self, object_id: &str) -> Result<(), AppError> {
        let _com = ComScope::new();
        self.delete_with(object_id, false)
    }

    fn delete_bottom_up(&self, object_id: &str) -> Result<(), AppError> {
        for child in self.child_ids(object_id)? {
            self.delete_bottom_up(&child)?;
        }
        self.delete_with(object_id, false)
    }

    fn delete_with(&self, object_id: &str, recursive: bool) -> Result<(), AppError> {
        // SAFETY: COM 呼び出し。
        unsafe {
            let ids: IPortableDevicePropVariantCollection = CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(map_hresult)?;
            ids.Add(&PROPVARIANT::from(object_id))
                .map_err(map_hresult)?;
            // `Delete` は VT_LPWSTR の集合を要求する（`From<&str>` は VT_BSTR を作る）。
            ids.ChangeType(VT_LPWSTR.0).map_err(map_hresult)?;
            let options = if recursive {
                PORTABLE_DEVICE_DELETE_WITH_RECURSION
            } else {
                PORTABLE_DEVICE_DELETE_NO_RECURSION
            };
            self.content
                .Delete(options.0 as u32, &ids, std::ptr::null_mut())
                .map_err(map_hresult)
        }
    }

    /// `object_id` の名前を変える。名前の書き換えを受け付けないデバイスは
    /// [`AppError::Unsupported`]。
    pub(crate) fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。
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
            // 呼び出し全体が成功でも、プロパティ単位の失敗は結果の集合に VT_ERROR で載る。
            if let Ok(hr) = results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME)
                && hr.is_err()
            {
                return Err(map_hresult(hr.into()));
            }
            // 表示名（WPD_OBJECT_NAME）も揃える。拒まれても実名は変わっているので無視する。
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
    fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
        let _com = ComScope::new();
        let ids = self.child_ids(parent_id)?;
        // SAFETY: COM 呼び出し。
        let keys = unsafe { metadata_keys() }.map_err(map_hresult)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            // SAFETY: COM 呼び出し。
            match unsafe {
                self.properties
                    .GetValues(&HSTRING::from(id.as_str()), &keys)
            } {
                Ok(values) => out.push(unsafe { to_object(&id, &values) }),
                // 列挙と取得の間に消えた項目は飛ばす（端末側の操作と競合しうる）。
                Err(e) if matches!(map_hresult(e.clone()), AppError::PathNotFound(_)) => {}
                Err(e) => return Err(map_hresult(e)),
            }
        }
        // ルート直下は機能オブジェクト（ストレージ）だけを見せる。
        if parent_id == ROOT_ID {
            out.retain(|o| o.kind == WpdObjectKind::Storage);
        }
        Ok(out)
    }
}

/// アップロード中のストリーム。[`commit`](Self::commit) で確定、drop だけなら破棄。
pub(crate) struct WpdUpload {
    stream: IStream,
    buffer_size: usize,
}

// SAFETY: [`WpdSession`] と同じ（FTM のデバイスから得たストリーム）。
unsafe impl Send for WpdUpload {}

impl WpdUpload {
    /// デバイスが望む書き込み単位（小さすぎ・大きすぎは丸める）。
    pub(crate) fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    /// `buf` を書き切る。
    pub(crate) fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        let _com = ComScope::new();
        while !buf.is_empty() {
            let mut written = 0u32;
            let chunk = buf.len().min(u32::MAX as usize) as u32;
            // SAFETY: COM 呼び出し。`buf` は呼び出しの間生きている。
            let hr = unsafe {
                self.stream
                    .Write(buf.as_ptr().cast(), chunk, Some(&mut written))
            };
            if hr.is_err() {
                return Err(io_error_of(hr.into()));
            }
            if written == 0 {
                return Err(io::Error::new(
                    ErrorKind::WriteZero,
                    "WPD stream wrote 0 bytes",
                ));
            }
            buf = &buf[written as usize..];
        }
        Ok(())
    }

    /// 書き込みを確定し、作られたオブジェクトの ID を返す。
    pub(crate) fn commit(self) -> Result<String, AppError> {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。
        unsafe {
            self.stream.Commit(STGC_DEFAULT).map_err(map_hresult)?;
            let data: IPortableDeviceDataStream = self.stream.cast().map_err(map_hresult)?;
            let id = data.GetObjectID().map_err(map_hresult)?;
            Ok(take_pwstr(id))
        }
    }

    /// 書きかけを捨てる（デバイスに半端なオブジェクトを残さない）。
    pub(crate) fn cancel(self) {
        let _com = ComScope::new();
        // SAFETY: COM 呼び出し。失敗しても Commit していないのでオブジェクトは確定しない。
        unsafe {
            if let Ok(data) = self.stream.cast::<IPortableDeviceDataStream>() {
                let _ = data.Cancel();
            }
        }
    }
}

/// ダウンロード中のストリーム。
pub(crate) struct WpdDownload {
    stream: IStream,
}

// SAFETY: [`WpdSession`] と同じ（FTM のデバイスから得たストリーム）。
unsafe impl Send for WpdDownload {}

impl WpdDownload {
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let _com = ComScope::new();
        let mut read = 0u32;
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: COM 呼び出し。`buf` は呼び出しの間生きている。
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

/// 列挙・stat で取るプロパティの集合。
unsafe fn metadata_keys() -> windows::core::Result<IPortableDeviceKeyCollection> {
    // SAFETY: COM 呼び出し。
    unsafe {
        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
        for key in [
            &WPD_OBJECT_NAME,
            &WPD_OBJECT_ORIGINAL_FILE_NAME,
            &WPD_OBJECT_CONTENT_TYPE,
            &WPD_OBJECT_SIZE,
            &WPD_OBJECT_DATE_MODIFIED,
        ] {
            keys.Add(key)?;
        }
        Ok(keys)
    }
}

/// 取得したプロパティから [`WpdObject`] を組む。欠けた値は既定に落とす
/// （プロパティごとの対応はデバイス次第で、名前以外は欠けうる）。
unsafe fn to_object(id: &str, values: &IPortableDeviceValues) -> WpdObject {
    // SAFETY: COM 呼び出し。
    unsafe {
        let content_type = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).ok();
        let kind = match content_type {
            Some(t) if t == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT => WpdObjectKind::Storage,
            Some(t) if t == WPD_CONTENT_TYPE_FOLDER => WpdObjectKind::Folder,
            _ => WpdObjectKind::File,
        };
        // 実名は ORIGINAL_FILE_NAME。ストレージ（機能オブジェクト）は NAME しか持たない。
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
        WpdObject {
            id: id.to_string(),
            name,
            kind,
            size,
            modified,
        }
    }
}

unsafe fn string_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: COM 呼び出し。返された PWSTR は CoTaskMemAlloc 由来で、ここで解放する。
    unsafe { values.GetStringValue(key).ok().map(|p| take_pwstr(p)) }
}

/// WPD の日時（VT_DATE、端末のローカル時刻）を UTC の [`SystemTime`] へ。
fn system_time_of(value: &PROPVARIANT) -> Option<SystemTime> {
    // SAFETY: 読み取りだけの変換。VT_DATE 以外なら Err で None に落ちる。
    let ft: FILETIME = unsafe { PropVariantToFileTime(value, PSTF_LOCAL) }.ok()?;
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    // FILETIME は 1601-01-01 起点の 100ns 単位。0 は「値なし」。
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    if ticks == 0 {
        return None;
    }
    let since_unix = ticks.checked_sub(UNIX_EPOCH_TICKS)?;
    Some(UNIX_EPOCH + Duration::from_nanos(since_unix.saturating_mul(100)))
}

/// 新規オブジェクトのプロパティ集合を組む。
unsafe fn new_object_values(
    parent_id: &str,
    name: &str,
    content_type: &GUID,
    format: &GUID,
    size: Option<u64>,
) -> windows::core::Result<IPortableDeviceValues> {
    // SAFETY: COM 呼び出し。
    unsafe {
        let values: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
        let name = HSTRING::from(name);
        values.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent_id))?;
        // 端末によって片方しか見ない（だいなの「フォルダ作成が失敗するデバイス」はこの類）ので両方入れる。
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

/// CoTaskMemAlloc 由来の PWSTR を `String` にして解放する。
unsafe fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: 呼び出し側が CoTaskMemAlloc 由来の null 終端文字列を渡す。
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

const fn win32(code: WIN32_ERROR) -> HRESULT {
    HRESULT((code.0 & 0xFFFF) as i32 | 0x8007_0000_u32 as i32)
}

fn is_access_denied(e: &windows::core::Error) -> bool {
    e.code() == E_ACCESSDENIED || e.code() == win32(ERROR_ACCESS_DENIED)
}

fn is_not_supported(e: &AppError) -> bool {
    matches!(e, AppError::Unsupported)
}

/// 切断を示す HRESULT か（ケーブルを抜いた・端末がロックで応答を止めた）。
fn is_disconnect(code: HRESULT) -> bool {
    code == E_WPD_DEVICE_NOT_OPEN
        || code == E_WPD_DEVICE_IS_HUNG
        || [
            ERROR_DEVICE_NOT_CONNECTED,
            ERROR_DEV_NOT_EXIST,
            ERROR_GEN_FAILURE,
            ERROR_NOT_READY,
            ERROR_SEM_TIMEOUT,
            ERROR_BUSY,
        ]
        .into_iter()
        .any(|w| code == win32(w))
}

/// 入出力の途中で出た HRESULT を `io::Error` へ（切断は再接続判定に乗る種別へ）。
fn io_error_of(e: windows::core::Error) -> io::Error {
    let kind = if is_disconnect(e.code()) {
        ErrorKind::NotConnected
    } else if is_access_denied(&e) {
        ErrorKind::PermissionDenied
    } else {
        ErrorKind::Other
    };
    io::Error::new(kind, format!("WPD: {e}"))
}

/// WPD の HRESULT を [`AppError`] へ写す。
///
/// - 不在（`ERROR_NOT_FOUND` / `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`）→ `PathNotFound`。
///   キャッシュの ID が古かったときもこれになり、呼び出し側の引き直しの合図になる。
/// - 切断 → `Io(NotConnected)`。接続プールの「1 回だけ再接続」と、検索・ジョブの
///   「残りを打ち切る」判定（`is_connection_lost`）に乗る。
/// - 非対応（`E_NOTIMPL` / `ERROR_NOT_SUPPORTED`）→ `Unsupported`。
/// - 同名あり → `AlreadyExists`、拒否 → `PermissionDenied`。
pub(crate) fn map_hresult(e: windows::core::Error) -> AppError {
    let code = e.code();
    if [ERROR_NOT_FOUND, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
        .into_iter()
        .any(|w| code == win32(w))
    {
        return AppError::PathNotFound(e.message());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection_provider::is_disconnect_io_error;

    /// ケーブル抜去で返る HRESULT は再接続判定（`is_disconnect_io_error`）に乗る。
    #[test]
    fn unplug_maps_to_disconnect() {
        for code in [
            win32(ERROR_DEVICE_NOT_CONNECTED),
            win32(ERROR_GEN_FAILURE),
            E_WPD_DEVICE_NOT_OPEN,
        ] {
            let err = map_hresult(windows::core::Error::from_hresult(code));
            assert!(is_disconnect_io_error(&err), "{code:?} -> {err:?}");
        }
    }

    /// 不在は `PathNotFound`（`try_exists` が「無い」と表明し、キャッシュ引き直しの合図になる）。
    #[test]
    fn not_found_maps_to_path_not_found() {
        let err = map_hresult(windows::core::Error::from_hresult(win32(ERROR_NOT_FOUND)));
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// `win32` は `HRESULT_FROM_WIN32` と同じ値を作る。
    #[test]
    fn win32_matches_hresult_from_win32() {
        assert_eq!(win32(ERROR_NOT_FOUND).0 as u32, 0x8007_0490);
        assert_eq!(win32(ERROR_ACCESS_DENIED), E_ACCESSDENIED);
    }

    /// デバイスが無い開発機・CI でも列挙は空で成功する（エラーにしない）。
    #[test]
    fn enumerate_succeeds_without_devices() {
        assert!(enumerate_devices().is_ok());
    }
}
