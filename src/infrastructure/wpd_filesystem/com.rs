//! WPD COM API の薄い層（#1401）。
//!
//! デバイス列挙（`IPortableDeviceManager`）と、開いたデバイス 1 本ぶんの操作
//! （[`WpdSession`]）を、`String` と [`WpdObject`] だけで受け渡す関数へ包む。COM の型は
//! このファイルの外へ出さない。
//!
//! # アパートメントと `Send`
//!
//! 接続プールのセッションはスレッドをまたいで貸し出される（列挙の作業スレッド、STA のジョブ
//! スレッド、UI スレッド）。デバイスは **`PortableDeviceFTM`**（free-threaded marshaler を
//! 集約した実装）で生成する。FTM のオブジェクトはどのアパートメントからでもプロキシ無しで直接
//! 呼べるので、[`WpdSession`] を別スレッドへ渡してよい（`unsafe impl Send`）。
//! `PortableDevice`（アパートメント・スレッドの既定の実装）で生成すると、作ったアパートメント
//! 以外からの呼び出しが `RPC_E_WRONG_THREAD` になる。
//!
//! **FTM でも、生成したアパートメントが消えると使えなくなる**（実機 A208SH で実測）。当初は
//! 呼び出しごとに `ComScope`（STA）を取って外していたため、COM 未初期化のスレッドでは
//! 開いた直後にそのスレッドの STA が畳まれ、以後の呼び出しが `E_INVALIDARG`（0x80070057）に
//! なった。プロセスに COM の利用者が他にいなければ（テスト）、解放時に ACCESS_VIOLATION で落ちる。
//! 同じ呼び出し列でも、初期化を通しで保ったスレッドからは全部成功する。
//!
//! そこで次の 2 点で、WPD のオブジェクトが**消えないアパートメント（プロセスの MTA）**に住むようにする。
//!
//! - プロセスの MTA を `CoIncrementMTAUsage` で生かし続ける（[`keep_process_mta`]。一度だけ・解放しない）。
//! - デバイスは MTA のスレッドで開く（[`WpdSession::open`] は使い捨ての MTA スレッドで生成して返す）。
//!   各呼び出しの入口は [`mta_scope`]——未初期化のスレッドだけを MTA に入れ、STA のスレッド
//!   （ジョブ・UI）はそのまま使う（FTM なので STA からも直接呼べる）。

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
use windows::Win32::System::Variant::{PSTF_LOCAL, VT_ERROR, VT_LPWSTR};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR};

/// プロセスの MTA を、以後ずっと生かしておく（モジュール doc）。
///
/// MTA は、入っているスレッドが 1 本も無くなると畳まれ、そこに住む WPD のオブジェクトが
/// 使えなくなる。`CoIncrementMTAUsage` はスレッドを持たずに MTA を保持する（Windows 8 以降）。
/// クッキーは解放しない——WPD のオブジェクトはプールやキャッシュに残り、いつ最後の 1 つが
/// 消えるかを数えられないため。
fn keep_process_mta() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: 引数なしの COM 呼び出し。失敗しても以後の呼び出しが COM のエラーを返すだけ。
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::warn!("WPD: CoIncrementMTAUsage failed: {e}");
        }
    });
}

/// WPD を呼ぶ間の COM 初期化。未初期化のスレッドだけを MTA に入れ、抜けるときに外す
/// （[`ComScope::new_mta`]）。
///
/// 既に STA のスレッド（ジョブ・UI）では何もしない（FTM のオブジェクトは STA からも直接呼べる）。
/// MTA は [`keep_process_mta`] が生かしているので、外してもオブジェクトは消えない。
fn mta_scope() -> ComScope {
    keep_process_mta();
    ComScope::new_mta()
}

/// WPD 呼び出し 1 回の開始と終了を debug ログへ出す（`RUST_LOG=debug`）。
///
/// MTP は 1 デバイスへの要求を直列に処理し、終わっていない転送が 1 本あると他の要求が全部
/// 待たされる。止まったときにどの呼び出しが戻っていないかは、外からはこのログでしか分からない。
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
    let _com = mta_scope();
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
    /// 利用者向けのデバイス名（[`AppError::DeviceBusy`] の文言に差し込む）。
    name: String,
}

// SAFETY: デバイスは `PortableDeviceFTM` で生成しており、そこから得たインターフェースは
// free-threaded marshaler を集約した実体なので、どのアパートメントからも直接呼べる
// （モジュール doc）。プールは 1 セッションを同時に 1 スレッドへしか貸さない。
unsafe impl Send for WpdSession {}

impl Drop for WpdSession {
    fn drop(&mut self) {
        // ここで COM を初期化しない。初期化して Drop の末尾で外すと、フィールド（インター
        // フェース）の解放はその後に走るので、未初期化のスレッドでは外した後の解放になる。
        // オブジェクトは MTA に住み、MTA は生かしてあるので（モジュール doc）どのスレッドから
        // 解放してよい。
        // SAFETY: COM 呼び出し。閉じ損ねても参照解放で閉じるので結果は見ない。
        unsafe {
            let _ = self.device.Close();
        }
    }
}

impl WpdSession {
    /// `pnp_id` のデバイスを開く。読み書きで開けなければ読み取り専用で開き直す
    /// （PTP のカメラ等、書き込みアクセスを拒むデバイスがある）。
    ///
    /// 呼び出し側のスレッドが STA（ジョブ・UI）でもオブジェクトが MTA に住むよう、使い捨ての
    /// MTA スレッドで生成して返す（モジュール doc）。STA で生成すると、そのジョブスレッドが
    /// 終わった後にプールから貸し出されたセッションが使えなくなる。
    ///
    /// 開けないときは [`open_error`] で写す（`name` はその文言に差し込むデバイス名）。
    pub(crate) fn open(pnp_id: &str, name: &str) -> Result<Self, AppError> {
        let _trace = Trace::new("open", pnp_id);
        let id = pnp_id.to_string();
        let device_name = name.to_string();
        let opened = std::thread::spawn(move || {
            let _com = mta_scope();
            let id = HSTRING::from(id.as_str());
            // 開き直しは何も変えないので、占有中なら待ってやり直す（2 本目のセッションを開く
            // ときに 1 本目が転送中、など）。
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
                name: name.to_string(),
            })
        }
    }

    /// `object_id` の 1 オブジェクトのメタデータを引く。
    pub(crate) fn object(&self, object_id: &str) -> Result<WpdObject, AppError> {
        let _trace = Trace::new("object", object_id);
        let _com = mta_scope();
        // SAFETY: COM 呼び出し。
        unsafe {
            let keys = metadata_keys().map_err(map_hresult)?;
            let values = retry_busy("object", || {
                self.properties.GetValues(&HSTRING::from(object_id), &keys)
            })
            .map_err(|e| self.read_error(e))?;
            // 名前の読めないオブジェクトを「無い」とは言わない（実在物かもしれない。
            // `WpdObjectKind::Unreadable`）。読めない＝入出力の失敗として返す。
            if is_unreadable(&values) {
                return Err(AppError::Io(io::Error::other(format!(
                    "WPD: the properties of {object_id} cannot be read (is the device locked?)"
                ))));
            }
            Ok(to_object(object_id, &values))
        }
    }

    /// `parent_id` 直下の子オブジェクトの ID を列挙する。
    ///
    /// 占有中なら列挙を最初からやり直す（途中の `Next` だけをやり直すと、列挙子がどこまで
    /// 進んだかの保証が無い）。
    fn child_ids(&self, parent_id: &str) -> Result<Vec<String>, AppError> {
        let _trace = Trace::new("child_ids", parent_id);
        retry_busy("child_ids", || self.enumerate_child_ids(parent_id))
            .map_err(|e| self.read_error(e))
    }

    fn enumerate_child_ids(&self, parent_id: &str) -> windows::core::Result<Vec<String>> {
        // SAFETY: COM 呼び出し。`Next` が返した PWSTR は CoTaskMemAlloc 由来で、ここで解放する。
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
                // S_FALSE（要求より少ない）か 0 件で終わり。
                if hr != HRESULT(0) || fetched == 0 {
                    break;
                }
            }
            Ok(out)
        }
    }

    /// 読み取り系の失敗を [`AppError`] へ。[`retry_busy`] で待っても `ERROR_BUSY` のままなら
    /// [`AppError::DeviceBusy`]（転送中の案内）。実機 A208SH では、読むのを止めたダウンロードの
    /// ストリームがあると、別セッションのダウンロード開始が 1 秒待っても拒まれた（wpd.md §7.1）。
    fn read_error(&self, e: windows::core::Error) -> AppError {
        read_error_of(e, &self.name)
    }

    /// `parent_id` 配下にフォルダーを作り、新しいオブジェクト ID を返す。
    pub(crate) fn create_folder(&self, parent_id: &str, name: &str) -> Result<String, AppError> {
        let _trace = Trace::new("create_folder", format!("{parent_id}/{name}"));
        let _com = mta_scope();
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
        let _trace = Trace::new("begin_upload", format!("{parent_id}/{name} ({size} bytes)"));
        let _com = mta_scope();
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
        let _trace = Trace::new("open_download", object_id);
        let _com = mta_scope();
        // SAFETY: COM 呼び出し。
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
                AppError::Io(io::Error::other("WPD did not return a download stream"))
            })?;
            Ok(WpdDownload { stream })
        }
    }

    /// `object_id` を（配下ごと）削除する。再帰削除を受け付けないデバイスでは、配下を先に
    /// 1 件ずつ消してから自身を消す。
    pub(crate) fn delete(&self, object_id: &str) -> Result<(), AppError> {
        let _trace = Trace::new("delete", object_id);
        let _com = mta_scope();
        match self.delete_with(object_id, true) {
            Err(e) if is_not_supported(&e) => self.delete_bottom_up(object_id),
            other => other,
        }
    }

    /// `object_id` 1 つだけを消す（子があればデバイスが拒む）。空フォルダーの削除用。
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
            // 項目単位で削除を拒まれても呼び出しは `S_FALSE` で返り（windows-rs では `Ok`）、
            // 失敗は結果の集合に `VT_ERROR` で載る。見ないと拒まれた削除が成功に化け、
            // キャッシュから消えたうえに削除済みとして記録される（PR #2753 のレビュー）。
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

    /// `object_id` の名前を変える。名前の書き換えを受け付けないデバイスは
    /// [`AppError::Unsupported`]。
    pub(crate) fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
        let _trace = Trace::new("rename", format!("{object_id} -> {new_name}"));
        let _com = mta_scope();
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
        let _com = mta_scope();
        let ids = self.child_ids(parent_id)?;
        // SAFETY: COM 呼び出し。
        let keys = unsafe { metadata_keys() }.map_err(map_hresult)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            // SAFETY: COM 呼び出し。
            match retry_busy("children", || unsafe {
                self.properties
                    .GetValues(&HSTRING::from(id.as_str()), &keys)
            }) {
                Ok(values) => out.push(unsafe { to_object(&id, &values) }),
                // 列挙と取得の間に消えた項目は飛ばす（端末側の操作と競合しうる）。
                Err(e) if matches!(map_hresult(e.clone()), AppError::PathNotFound(_)) => {}
                Err(e) => return Err(self.read_error(e)),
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
        let _com = mta_scope();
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
        let _trace = Trace::new("commit", String::new());
        let _com = mta_scope();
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
        let _trace = Trace::new("cancel", String::new());
        let _com = mta_scope();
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

// 読み取りの終わりを debug ログに残すためだけの Drop。開いたままのダウンロードがあると端末は
// 他の要求を `ERROR_BUSY` で拒むので、止まったときに「読み終えて手放したか」を追えるようにする。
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

/// 項目単位の結果の集合から、`VT_ERROR` の値（HRESULT）を並び順で取り出す。`VT_ERROR` で
/// ない要素（成功を表す実装もある）は `None`。
unsafe fn item_codes(
    results: &IPortableDevicePropVariantCollection,
) -> windows::core::Result<Vec<Option<HRESULT>>> {
    // SAFETY: COM 呼び出し。`GetAt` は値を書き込み先へ複製するので、ここで解放してよい。
    unsafe {
        let mut count = 0u32;
        // windows-rs のメタデータは出力引数を `*const` で宣言しているが、実際は書き込まれる。
        // 共有参照から書かせないよう、可変の場所から生ポインターを作って渡す。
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

/// 項目単位の結果のうち、最初の失敗（`VT_ERROR` の失敗コード）。全部成功なら `None`。
fn first_item_error(codes: &[Option<HRESULT>]) -> Option<HRESULT> {
    codes.iter().flatten().copied().find(|hr| hr.is_err())
}

/// 列挙には載るのに名前が読めないオブジェクトか（[`WpdObjectKind::Unreadable`]）。
///
/// 実機 A208SH の画面ロック中に DCIM で実測: 子 5 件すべてが、`GetValues` は成功するのに名前・
/// 元のファイル名・大きさ・更新日時がプロパティ単位で `ERROR_NOT_FOUND` になり、ID と種別だけが
/// 返った（ロックを解除して抜き差しした後は、同じ DCIM の 5 件が名前付きで返った）。そのまま
/// 並べると名前の代わりに ID（`oB44`）が出て、開くと端末が応答せず `ERROR_DEVICE_UNREACHABLE`
/// まで待たされる。本当に消えたハンドルか、ロック中で読めないだけかは区別できないので、
/// 一覧には出さず、不在の根拠にも使わない。
/// 名前の 2 つが揃って `ERROR_NOT_FOUND` のときだけ該当する（どちらかが取れるなら読める）。
unsafe fn is_unreadable(values: &IPortableDeviceValues) -> bool {
    let not_found = win32(ERROR_NOT_FOUND);
    // SAFETY: COM 呼び出し。値が VT_ERROR でなければ Err になり「消えていない」側へ倒れる。
    unsafe {
        [&WPD_OBJECT_NAME, &WPD_OBJECT_ORIGINAL_FILE_NAME]
            .into_iter()
            .all(|key| values.GetErrorValue(key).is_ok_and(|hr| hr == not_found))
    }
}

/// 取得したプロパティから [`WpdObject`] を組む。欠けた値は既定に落とす
/// （プロパティごとの対応はデバイス次第で、名前以外は欠けうる）。
unsafe fn to_object(id: &str, values: &IPortableDeviceValues) -> WpdObject {
    // SAFETY: COM 呼び出し。
    unsafe {
        let content_type = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).ok();
        let kind = match content_type {
            _ if is_unreadable(values) => WpdObjectKind::Unreadable,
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

/// 端末が要求を `ERROR_BUSY` で拒んだとき、読み取り系がやり直す前に待つ間隔（#2759）。
///
/// MTP は 1 台への要求を同時に 1 本しか処理せず、重なると端末が `ERROR_BUSY` を返す
/// （プールのセッションが 2 本あれば、一覧と転送は並びうる）。重なりは短いので、待ってやり直せば通る。
/// 待ちの合計に上限を置く——拒まれ続けるならそのまま返す。
const BUSY_RETRY_DELAYS: [Duration; 5] = [Duration::from_millis(200); 5];

fn is_busy(e: &windows::core::Error) -> bool {
    e.code() == win32(ERROR_BUSY)
}

/// **読み取り系（やり直しても何も変えない呼び出し）だけ**を、`ERROR_BUSY` のあいだ
/// [`BUSY_RETRY_DELAYS`] で待ってやり直す。書き込み（作成・書き込み・確定・改名・削除）には
/// 使わない——接続型 FS の契約どおり、書き込みの再試行は呼び出し側が明示する。
///
/// 呼び出し点は 5 か所で、どれも失敗を [`WpdSession::read_error`] で写す（`open` だけは
/// [`open_error`]）: `WpdSession::open`（`Open`）・`object`（`GetValues`）・`child_ids`
/// （`EnumObjects`〜`Next`）・`children`（項目ごとの `GetValues`）・`open_download`
/// （`Transfer`〜`GetStream`）。**配線は COM に触れるので単体テストでは検出できない**
/// （外すと案内が生の `Io` に戻る）。実機テスト `live_busy_is_retried_or_reported` で確かめる。
fn retry_busy<T>(
    what: &str,
    op: impl FnMut() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    retry_busy_with(what, &BUSY_RETRY_DELAYS, std::thread::sleep, op)
}

/// [`retry_busy`] の本体（待ち方をテストで差し替える）。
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

/// [`WpdSession::read_error`] の本体。`name` はデバイス名。
fn read_error_of(e: windows::core::Error, name: &str) -> AppError {
    if is_busy(&e) {
        return AppError::DeviceBusy(name.to_string());
    }
    map_hresult(e)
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
            // 画面ロック中や MTP が詰まったとき（実機 A208SH で実測）。抜き差しまで戻らないので、
            // 検索・ジョブの残りを打ち切る側（`is_connection_lost`）に乗せる。
            ERROR_DEVICE_UNREACHABLE,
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

/// [`WpdSession::open`] の開くスレッドの結末を返り値へ（開けなければ [`open_error`]、
/// スレッドが panic したら未接続）。`name` はデバイス名。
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

/// [`WpdSession::open`] で開けなかったときの写像（#2760）。`name` はデバイス名。
///
/// - 占有中・応答なし（`ERROR_BUSY` / `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` /
///   `ERROR_SEM_TIMEOUT`）→ `DeviceUnresponsive`。ケーブルはつながっているので、
///   「つないでください」と案内しない。画面ロックではここへ来ない（`Open` は成功する、
///   wpd.md §7）。
/// - 不在・切断・その他の入出力エラー → `DeviceNotConnected`。`PathNotFound` のまま返すと
///   `try_exists` が「その場所は無い」と表明してしまう。
/// - 拒否などそれ以外は [`map_hresult`] のまま。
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

    /// `codes` を順に返す呼び出しを `retry_busy_with` に通し、結果・呼ばれた回数・待った間隔を返す。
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

    /// 占有中で拒まれても、待ってやり直せば通る（#2759）。
    #[test]
    fn busy_is_retried_then_succeeds() {
        let busy = win32(ERROR_BUSY);
        let (result, calls, slept) = run_retry(&[busy, busy]);
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls, 3);
        assert_eq!(slept, BUSY_RETRY_DELAYS[..2].to_vec());
    }

    /// 拒まれ続けたら、待ちの上限で `ERROR_BUSY` のまま返す（いつまでも待たない）。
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

    /// 占有中以外のエラーはやり直さず、待たずに返す（不在・切断はそのまま上の層の判定へ）。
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

    /// 待っても占有中のままの読み取りは `DeviceBusy`（転送中の案内）。それ以外は従来の写像のまま
    /// （#2759）。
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
        let err = read(win32(ERROR_DEVICE_UNREACHABLE));
        assert!(
            crate::domain::connection_provider::is_disconnect_io_error(&err),
            "{err:?}"
        );
    }

    /// ケーブル抜去で返る HRESULT は再接続判定（`is_disconnect_io_error`）に乗る。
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

    /// 不在は `PathNotFound`（`try_exists` が「無い」と表明し、キャッシュ引き直しの合図になる）。
    #[test]
    fn not_found_maps_to_path_not_found() {
        let err = map_hresult(windows::core::Error::from_hresult(win32(ERROR_NOT_FOUND)));
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// 開けなかった理由で文言を分ける（#2760）。占有中・応答なしは「応答しません」、
    /// 不在・切断は「接続されていません」、拒否はそのまま。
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

    /// `open` の結末は `open_error` を通り（`map_hresult` のままだと未接続も応答なしも
    /// `Io(NotConnected)` で出て、`try_exists` が不在と答える）、panic は未接続になる。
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

    /// `Delete` が項目単位で拒んだ削除（`VT_ERROR` の失敗コード）を成功にしない。`S_OK` の
    /// `VT_ERROR` や `VT_ERROR` でない要素は成功扱い。
    #[test]
    fn delete_item_errors_are_not_success() {
        assert_eq!(first_item_error(&[]), None);
        assert_eq!(first_item_error(&[None, Some(HRESULT(0))]), None);
        assert_eq!(
            first_item_error(&[Some(HRESULT(0)), Some(E_ACCESSDENIED)]),
            Some(E_ACCESSDENIED)
        );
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

    /// 実機（`#[ignore]`。端末をつないで手で回す）: 開くスレッドと使うスレッドが別で、
    /// どちらも COM を保持しない——一覧の作業スレッドがプールのセッションを借りるのと同じ条件で、
    /// 一覧・作成・書き込み・読み戻し・改名・削除が通る。
    ///
    /// 呼び出しごとに STA を取って外していた版は、この条件のルートの列挙で `E_INVALIDARG` に
    /// なり、テストプロセスは解放時に ACCESS_VIOLATION で落ちた（実機 A208SH で実測）。
    /// 端末のストレージ直下に `nextfiler-live-test-<時刻>` を作り、最後に消す。
    /// 他の実機テストと並行させると端末が `ERROR_BUSY` を返すので `--test-threads=1` で回す。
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
            // ストレージ直下の各フォルダーを 1 段ずつ一覧する。実体の無い項目（名前が ID の
            // まま）は出さず、どのフォルダーも端末の応答待ちで止まらない。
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
            // 前の回が途中で落ちて残した作業フォルダーを片付ける。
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
            // 読み取りストリームを開いたままだと改名は `ERROR_BUSY` で拒まれる。
            drop(download);
            match session.rename(&file, "データ 2.bin") {
                Ok(()) => assert_eq!(session.object(&file).unwrap().name, "データ 2.bin"),
                Err(e) => eprintln!("rename not supported by this device: {e}"),
            }
            let name = session.object(&file).unwrap().name;
            // 上書き: 本物の書き込み経路（`WpdWriter`）で、同名の既存ファイルを置き換える。
            // 同名を作らせない端末（Android）でも、一時名で書いて入れ替えるので通る。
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
            // 削除がデバイスで効いたこと（呼び出しの成功だけでなく、一覧から消えていること）。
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

    /// 実機（`#[ignore]`）: 同じ端末へ 2 本のセッションから要求を重ねる（#2759）。
    ///
    /// 実機 A208SH での実測（wpd.md §10）:
    ///
    /// - ダウンロードの読み始めの直後に出した一覧は `ERROR_BUSY` で拒まれ、200ms 待つと通る
    ///   → やり直しで通る。
    /// - ダウンロードのストリームを開いたまま読むのを止めていると、別セッションのダウンロード開始は
    ///   拒まれ続ける → 待ちの上限の後に `DeviceBusy`。メタデータ（`GetValues`）は通る。
    /// - 一覧どうしを並べても拒まれない。
    ///
    /// 端末のストレージ直下に `nextfiler-busy-test-<時刻>` を作り、最後に消す。
    /// `--test-threads=1` で回す。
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

        // 読み始めの直後に出した一覧は、拒まれても待ってやり直して通る。
        // セッションは Sync でないので、別スレッドへは move して返してもらう。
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
        // 重なりを作れていたこと（即答なら、やり直しの経路を通っていない）。
        assert!(waited >= BUSY_RETRY_DELAYS[0], "{waited:?}");

        // 読むのを止めたストリームがあると、2 本目のダウンロード開始は拒まれ続けて DeviceBusy。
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

        // 一覧どうしは並べても失敗しない。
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

    /// 名前の 2 つが揃って `ERROR_NOT_FOUND` の項目だけが「実体なし」。片方でも取れれば実在
    /// （ストレージは `ORIGINAL_FILE_NAME` を持たず `NAME` だけ）。
    #[test]
    fn unreadable_needs_both_names_not_found() {
        let _com = mta_scope();
        // SAFETY: COM 呼び出し（デバイスに依存しない値の集合）。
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
