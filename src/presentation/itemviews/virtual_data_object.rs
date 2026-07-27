//! クラウド／アーカイブ FS → 外部アプリ（Explorer 等）へのドラッグ（遅延レンダリング, #597）。
//!
//! 既存の Nextfiler→外部ドラッグ（#589）は `CF_HDROP`（物理ファイルパスの配列）でデータを渡すため、
//! `gdrive://<id>` 等の仮想パスやアーカイブ内の未展開ファイルは実体が無く渡せない。本モジュールは
//! **遅延レンダリング**で非ローカルソースを外部へ供給する独自 [`IDataObject`] を提供する。
//!
//! - `CFSTR_FILEDESCRIPTORW`（`FILEGROUPDESCRIPTORW`）: ドラッグ中はファイル名・サイズ・属性の
//!   メタ情報のみ提供する。
//! - `CFSTR_FILECONTENTS`（`TYMED_ISTREAM`, `lindex=i`）: ドロップ先が i 番目のファイルを要求した
//!   瞬間に [`FileSystem::open_read`] でその場ダウンロード／展開し、[`ReadStream`]（`IStream`）で
//!   本体を供給する。
//!
//! `IDataObjectAsyncCapability` を実装してドロップ後の本体転送をドロップ先のワーカースレッドで
//! 行わせ、`DoDragDrop` を即座に返して UI スレッドを固めない。`windows` の `#[implement]` は既定で
//! アジャイル（フリースレッドマーシャラ）のため、クロスプロセスの `IStream::Read` は OS の RPC
//! ワーカースレッド上で実行され、UI スレッドを巻き込まない。
//!
//! 同じデータオブジェクトをクリップボードへも載せる（#874,
//! [`make_virtual_clipboard_data_object`]）。D&D との違いは 2 点で、(1) 効果の伝え方が
//! `DoDragDrop` の `dwOKEffects` ではなく `CFSTR_PREFERREDDROPEFFECT`（貼り付け側が読む形式）に
//! なるため自前で供給する、(2) move（カット）は扱わない。遅延レンダリングのまま元を消すと、
//! 貼り付けが起きる前・複数回貼り付け・そもそも貼り付けられずに終わる、のいずれとも整合しない
//! ため、クリップボードはコピー固定にする（`allow_move = false`, `move_sources` 空）。

use crate::domain::FileSystem;
use std::ffi::c_void;
use std::io::Read;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_FAIL, E_NOTIMPL, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK,
    STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE,
    STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR,
    STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI,
    FD_UNICODE, FILEDESCRIPTORW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
    SHCreateStdEnumFmtEtc,
};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, Result as WinResult, implement, w};

/// 「Nextfiler 自身が載せた仮想データ」を識別する私的クリップボード形式。内部ペインへ
/// ドロップ（#597）／貼り付け（#874）されたとき、受け側が遅延レンダリングではなく効率的な
/// クロス FS 転送（`handle_internal_drop` / `submit_transfer`）へ合流できるよう、データには
/// 自プロセス ID を載せて同一インスタンス由来かを確認する。
const VIRTUAL_SOURCE_FORMAT: PCWSTR = w!("NextfilerVirtualSource");

/// 渡された `IDataObject` が「このプロセス自身の」仮想ファイルのドラッグ／クリップボード投入か
/// 判定する。マーカー形式のデータ（自プロセス ID）が現在のプロセス ID と一致するときだけ `true`。
/// 別アプリ／別インスタンスの仮想データでは `false`（自分の選択・自分の記録をソースに誤用しない
/// ため）。
pub fn is_own_virtual_source(data: &IDataObject) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(VIRTUAL_SOURCE_FORMAT) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return false;
        };
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let same = if p.is_null() {
            false
        } else {
            let pid = *p;
            let _ = GlobalUnlock(medium.u.hGlobal);
            pid == GetCurrentProcessId()
        };
        ReleaseStgMedium(&mut medium);
        same
    }
}

/// ドラッグするエントリ 1 件のメタ情報。`FILEGROUPDESCRIPTORW` の 1 記述子に対応する。
#[derive(Clone, Debug)]
pub struct VirtualEntry {
    /// FS 上のパス（`gdrive://<id>` やアーカイブ内相対パス）。`is_dir` のときは未使用。
    pub path: PathBuf,
    /// ドラッグ内での相対表示名。フォルダ配下は `"dir/sub/file"`（Phase 3）。
    pub rel_name: String,
    /// バイトサイズ（不明なら 0）。
    pub size: u64,
    /// ディレクトリか。`true` のとき本体（`CFSTR_FILECONTENTS`）は供給しない。
    pub is_dir: bool,
}

// ===================== IStream（遅延レンダリングの本体供給） =====================

struct ReadStreamState {
    reader: Box<dyn Read + Send>,
    pos: u64,
}

/// `Box<dyn Read>` を前方読み取り専用の `IStream` として公開するラッパー。`Read` は逐次 pull、
/// `Stat` は既知サイズ返却、`Seek` は現在位置取得と前方スキップのみ対応する（巻き戻し不可）。
#[implement(IStream)]
struct ReadStream {
    inner: Mutex<ReadStreamState>,
    size: u64,
}

impl ReadStream {
    fn new(reader: Box<dyn Read + Send>, size: u64) -> Self {
        Self {
            inner: Mutex::new(ReadStreamState { reader, pos: 0 }),
            size,
        }
    }
}

impl ISequentialStream_Impl for ReadStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_FAIL;
        }
        let buf = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, cb as usize) };
        let mut st = self.inner.lock().unwrap();
        match st.reader.read(buf) {
            Ok(n) => {
                st.pos += n as u64;
                if !pcbread.is_null() {
                    unsafe { *pcbread = n as u32 };
                }
                S_OK
            }
            Err(_) => {
                if !pcbread.is_null() {
                    unsafe { *pcbread = 0 };
                }
                E_FAIL
            }
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for ReadStream_Impl {
    fn Seek(
        &self,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> WinResult<()> {
        let mut st = self.inner.lock().unwrap();
        let target: i64 = if dworigin == STREAM_SEEK_SET {
            dlibmove
        } else if dworigin == STREAM_SEEK_CUR {
            st.pos as i64 + dlibmove
        } else if dworigin == STREAM_SEEK_END {
            self.size as i64 + dlibmove
        } else {
            return Err(STG_E_INVALIDFUNCTION.into());
        };
        if target < st.pos as i64 {
            // 前方読み取り専用ストリームのため巻き戻しは不可。
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        let mut to_skip = target as u64 - st.pos;
        let mut tmp = [0u8; 8192];
        while to_skip > 0 {
            let want = to_skip.min(tmp.len() as u64) as usize;
            match st.reader.read(&mut tmp[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    st.pos += n as u64;
                    to_skip -= n as u64;
                }
                Err(_) => return Err(E_FAIL.into()),
            }
        }
        if !plibnewposition.is_null() {
            unsafe { *plibnewposition = st.pos };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> WinResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        pstm: Ref<IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> WinResult<()> {
        let dest = pstm.ok()?;
        let mut total_read = 0u64;
        let mut total_written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut remaining = cb;
        let mut st = self.inner.lock().unwrap();
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = st.reader.read(&mut buf[..want]).map_err(|_| E_FAIL)?;
            if n == 0 {
                break;
            }
            st.pos += n as u64;
            total_read += n as u64;
            let mut written = 0u32;
            unsafe { dest.Write(buf.as_ptr() as *const c_void, n as u32, Some(&mut written)) }
                .ok()?;
            total_written += written as u64;
            remaining -= n as u64;
        }
        if !pcbread.is_null() {
            unsafe { *pcbread = total_read };
        }
        if !pcbwritten.is_null() {
            unsafe { *pcbwritten = total_written };
        }
        Ok(())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Ok(())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> WinResult<()> {
        if pstatstg.is_null() {
            return Err(E_FAIL.into());
        }
        let stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        unsafe { *pstatstg = stat };
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ===================== IDataObject（仮想ファイルの記述子＋本体供給） =====================

/// 非ローカル→外部 move 完了後の元削除要求のペイロード（`AppMessage::VirtualMoveDelete`）。
/// `EndOperation`（非同期転送完了）がワーカースレッドから投函し、UI スレッドのハンドラが
/// `submit_delete` で FS-aware・Undo 連携の削除を投入する。
pub struct VirtualMoveDeletePayload {
    pub fs: Arc<dyn FileSystem>,
    /// 削除対象の top-level（path, 表示名）。ドラッグ起動時に確定（後続の選択変更に影響されない）。
    pub items: Vec<(PathBuf, String)>,
}

/// 非ローカルソースを外部へ供給する独自 `IDataObject`。`CFSTR_FILEDESCRIPTORW` と
/// `CFSTR_FILECONTENTS` のみを生成し、ドラッグ画像等のヘルパー書き込み（`SetData`）は受理して
/// 破棄する。`performed_effect` はドロップ先が `CFSTR_PERFORMEDDROPEFFECT` で通知した実効果
/// （move 判定用, Phase 4）。
///
/// `IDataObjectAsyncCapability` で非同期転送を有効化（`async_mode` 既定 true）するため、ドロップ
/// 完了（`DoDragDrop` 復帰）後も `GetData`/`open_read` がワーカースレッドで継続し得る。よって外部
/// move の元削除は転送中の読み取りと衝突しないよう `EndOperation` まで遅延し、`main_hwnd` へ
/// `AppMessage::VirtualMoveDelete` を投函して UI スレッドに委ねる。
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct VirtualFileDataObject {
    fs: Arc<dyn FileSystem>,
    entries: Arc<Vec<VirtualEntry>>,
    /// 外部 move 完了時の削除対象 top-level（path, 表示名）。
    move_sources: Vec<(PathBuf, String)>,
    /// 削除要求の投函先メインウィンドウ（`WindowState` を持つ）。`HWND` は Send でないため isize で保持。
    main_hwnd: isize,
    /// 書き込み可能ソースか（move 元削除が可能か）。読み取り専用アーカイブは false。
    allow_move: bool,
    /// `CFSTR_PREFERREDDROPEFFECT` として供給する効果（#874）。クリップボード投入時のみ
    /// `Some(DROPEFFECT_COPY)`。D&D は効果を `DoDragDrop` の `dwOKEffects` で伝えるため `None`。
    preferred_effect: Option<u32>,
    cf_filedescriptor: u16,
    cf_filecontents: u16,
    cf_preferred: u16,
    cf_performed: u16,
    cf_marker: u16,
    performed_effect: Arc<AtomicU32>,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
    /// `StartOperation` が呼ばれた（＝ドロップ先が非同期転送を採用した）か。`run_virtual_file_drag`
    /// が `DoDragDrop` 復帰後に参照し、true なら元削除を `EndOperation` に委ねる。
    async_started: Arc<AtomicBool>,
    /// 元削除要求を二重投函しないためのガード。
    delete_posted: AtomicBool,
}

impl VirtualFileDataObject {
    fn new(
        fs: Arc<dyn FileSystem>,
        entries: Vec<VirtualEntry>,
        move_sources: Vec<(PathBuf, String)>,
        main_hwnd: HWND,
        allow_move: bool,
        preferred_effect: Option<DROPEFFECT>,
    ) -> Self {
        let reg = |s: PCWSTR| unsafe { RegisterClipboardFormatW(s) } as u16;
        Self {
            fs,
            entries: Arc::new(entries),
            move_sources,
            main_hwnd: main_hwnd.0 as isize,
            allow_move,
            preferred_effect: preferred_effect.map(|e| e.0),
            cf_filedescriptor: reg(CFSTR_FILEDESCRIPTORW),
            cf_filecontents: reg(CFSTR_FILECONTENTS),
            cf_preferred: reg(w!("Preferred DropEffect")),
            cf_performed: reg(w!("Performed DropEffect")),
            cf_marker: reg(VIRTUAL_SOURCE_FORMAT),
            performed_effect: Arc::new(AtomicU32::new(DROPEFFECT_NONE.0)),
            // 非同期転送を広告し、ドロップ先（Explorer 等）にワーカースレッドで本体を引かせて
            // `DoDragDrop` を即時復帰させる（UI スレッドを固めない, #597 主目的）。
            async_mode: AtomicBool::new(true),
            in_operation: AtomicBool::new(false),
            async_started: Arc::new(AtomicBool::new(false)),
            delete_posted: AtomicBool::new(false),
        }
    }

    /// 外部 move 完了時、転送が完了した `EndOperation` の時点で元削除要求を UI スレッドへ投函する。
    /// 二重投函はガードし、書き込み可能ソース・move 効果・削除対象ありのときだけ送る。
    fn post_move_delete_if_needed(&self, effective: u32) {
        if !self.allow_move
            || effective & DROPEFFECT_MOVE.0 == 0
            || self.move_sources.is_empty()
            || self.main_hwnd == 0
        {
            return;
        }
        if self
            .delete_posted
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let payload = VirtualMoveDeletePayload {
            fs: self.fs.clone(),
            items: self.move_sources.clone(),
        };
        crate::presentation::windows::main_window::app_message::post_app_message(
            HWND(self.main_hwnd as *mut _),
            crate::presentation::windows::main_window::app_message::AppMessage::VirtualMoveDelete(
                payload,
            ),
        );
    }
}

/// `FILEGROUPDESCRIPTORW`（`cItems` + `FILEDESCRIPTORW` 配列, ともに `packed(1)`）をバイト列へ
/// 直列化する。`open_read` に依存しない純粋関数。
fn serialize_group_descriptor(entries: &[VirtualEntry]) -> Vec<u8> {
    let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
    let mut buf = Vec::with_capacity(4 + entries.len() * fd_size);
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        let fd = make_descriptor(e);
        let bytes = unsafe { std::slice::from_raw_parts(&fd as *const _ as *const u8, fd_size) };
        buf.extend_from_slice(bytes);
    }
    buf
}

/// 1 エントリの `FILEDESCRIPTORW` を組み立てる。
fn make_descriptor(entry: &VirtualEntry) -> FILEDESCRIPTORW {
    let mut fd = FILEDESCRIPTORW::default();
    let mut flags = FD_UNICODE.0 as u32 | FD_ATTRIBUTES.0 as u32;
    if !entry.is_dir {
        flags |= FD_FILESIZE.0 as u32 | FD_PROGRESSUI.0 as u32;
    }
    fd.dwFlags = flags;
    fd.dwFileAttributes = if entry.is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };
    if !entry.is_dir {
        fd.nFileSizeHigh = (entry.size >> 32) as u32;
        fd.nFileSizeLow = (entry.size & 0xFFFF_FFFF) as u32;
    }
    // cFileName は 260 要素。末尾 NUL を残すため最大 259 要素まで。packed 構造体のフィールドへ
    // 直接参照を取ると未アライン参照になるため、ローカル配列を組んでから丸ごと代入する。
    let mut name = [0u16; 260];
    for (i, c) in entry.rel_name.encode_utf16().take(259).enumerate() {
        name[i] = c;
    }
    fd.cFileName = name;
    fd
}

/// `TYMED_HGLOBAL` の `FORMATETC`（`DVASPECT_CONTENT` / 全体）を作る。
fn hglobal_format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// `HGLOBAL` を保持する `STGMEDIUM`（受領側が `ReleaseStgMedium` で解放）を作る。
fn hglobal_medium(h: HGLOBAL) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// `IStream` を保持する `STGMEDIUM`（受領側が `Release` で解放）を作る。
fn istream_medium(stream: IStream) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_ISTREAM.0 as u32,
        u: STGMEDIUM_0 {
            pstm: ManuallyDrop::new(Some(stream)),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// バイト列を移動可能・ゼロ初期化（`GHND`）の `HGLOBAL` へコピーする。
unsafe fn alloc_hglobal(bytes: &[u8]) -> WinResult<HGLOBAL> {
    let h = unsafe { GlobalAlloc(GHND, bytes.len())? };
    let p = unsafe { GlobalLock(h) } as *mut u8;
    if p.is_null() {
        return Err(E_FAIL.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
    }
    Ok(h)
}

impl IDataObject_Impl for VirtualFileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        let f = unsafe { &*pformatetcin };
        if f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            let bytes = serialize_group_descriptor(&self.entries);
            let h = unsafe { alloc_hglobal(&bytes)? };
            Ok(hglobal_medium(h))
        } else if f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0 {
            let idx = if f.lindex < 0 {
                0usize
            } else {
                f.lindex as usize
            };
            let entry = self
                .entries
                .get(idx)
                .ok_or_else(|| windows::core::Error::from(DV_E_FORMATETC))?;
            if entry.is_dir {
                return Err(DV_E_FORMATETC.into());
            }
            let reader = self
                .fs
                .open_read(&entry.path)
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            let stream: IStream = ReadStream::new(reader, entry.size).into();
            Ok(istream_medium(stream))
        } else if f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            // 自インスタンス識別用に自プロセス ID を載せる（内部ドロップ／内部貼り付け判定用）。
            let pid = unsafe { GetCurrentProcessId() };
            let h = unsafe { alloc_hglobal(&pid.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else if let Some(effect) = self.preferred_effect
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0
        {
            // クリップボード（#874）の貼り付け側は `dwOKEffects` を見られないため、この形式で
            // コピー／移動を知る。仮想データはコピー固定（`make_virtual_clipboard_data_object`）。
            let h = unsafe { alloc_hglobal(&effect.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else {
            Err(DV_E_FORMATETC.into())
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        let f = unsafe { &*pformatetc };
        let descr = f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let cont = f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0;
        let marker = f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let preferred = self.preferred_effect.is_some()
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        if descr || cont || marker || preferred {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> WinResult<()> {
        let f = unsafe { &*pformatetc };
        // ドロップ先が通知する実効果（move 判定用, Phase 4）だけ拾い、他のヘルパー書き込みは破棄する。
        if f.cfFormat == self.cf_performed {
            let medium = unsafe { &*pmedium };
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                let p = unsafe { GlobalLock(medium.u.hGlobal) } as *const u32;
                if !p.is_null() {
                    self.performed_effect.store(unsafe { *p }, Ordering::SeqCst);
                    unsafe {
                        let _ = GlobalUnlock(medium.u.hGlobal);
                    }
                }
            }
        }
        if frelease.as_bool() {
            unsafe { ReleaseStgMedium(pmedium as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // マーカーも列挙に載せる。クリップボード経由（#874）では受け側が `GetData` を試す前に
        // `IsClipboardFormatAvailable` で自前データかを判定でき、そちらは列挙結果に基づくため。
        let mut fmts = vec![
            hglobal_format(self.cf_filedescriptor),
            FORMATETC {
                cfFormat: self.cf_filecontents,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
            hglobal_format(self.cf_marker),
        ];
        if self.preferred_effect.is_some() {
            fmts.push(hglobal_format(self.cf_preferred));
        }
        unsafe { SHCreateStdEnumFmtEtc(&fmts) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for VirtualFileDataObject_Impl {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> WinResult<()> {
        self.async_mode
            .store(fdoopasync.as_bool(), Ordering::SeqCst);
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(self.async_mode.load(Ordering::SeqCst).into())
    }

    fn StartOperation(
        &self,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
    ) -> WinResult<()> {
        self.in_operation.store(true, Ordering::SeqCst);
        // 非同期転送が採用された印。run_virtual_file_drag が DoDragDrop 復帰後に参照し、
        // 元削除を EndOperation 側へ委ねる（即時削除しない）。
        self.async_started.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(self.in_operation.load(Ordering::SeqCst).into())
    }

    fn EndOperation(
        &self,
        hresult: HRESULT,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
        dweffects: u32,
    ) -> WinResult<()> {
        self.in_operation.store(false, Ordering::SeqCst);
        // 転送完了後（本体読み取りが終わってから）に外部 move の元削除を投函する。実効果は
        // performed（権威ある通知）を最優先し、無ければ EndOperation の dwEffects を使う。
        if hresult.is_ok() {
            let performed = self.performed_effect.load(Ordering::SeqCst);
            let effective = if performed != DROPEFFECT_NONE.0 {
                performed
            } else {
                dweffects
            };
            self.post_move_delete_if_needed(effective);
        }
        Ok(())
    }
}

/// 非ローカルソース（クラウド／アーカイブ）の選択エントリで `DoDragDrop` を起動する（モーダル）。
///
/// `dwOKEffects` に move を含めるのは書き込み可能なソース（クラウド）だけ。これは内部ドロップ
/// （`handle_internal_drop`）のクロス FS move を成立させ（OLE はターゲット効果を `dwOKEffects` で
/// マスクするため COPY だけだと move が NONE になる）、かつ外部 move 後の元削除を可能にするため。
/// 読み取り専用ソース（アーカイブ）は COPY 固定。
///
/// `main_hwnd` は `WindowState` を持つメインウィンドウ（非同期転送完了時の元削除要求の投函先）。
/// `move_sources` は外部 move 完了時に削除する top-level（path, 表示名）。
///
/// 戻り値は「**同期フォールバック**で呼び出し側が即時に元削除すべきか」。非同期転送が採用された
/// （`StartOperation` が呼ばれた）場合は元削除を `EndOperation` に委ねるため常に `false`。ドロップ先
/// が非同期を採らず同期ドロップになった場合のみ、`DoDragDrop` 復帰時点で転送は完了済みなので、
/// 書き込み可能ソース・MOVE のとき `true` を返す。内部ドロップは `ExternalDropTarget` が `COPY` を
/// 返し performed を設定しない（`handle_internal_drop` が move 時に元削除済み）ため `false`。
pub fn run_virtual_file_drag(
    main_hwnd: HWND,
    fs: Arc<dyn FileSystem>,
    entries: Vec<VirtualEntry>,
    move_sources: Vec<(PathBuf, String)>,
    right: bool,
) -> bool {
    if entries.is_empty() {
        return false;
    }
    let allow_move = fs.as_writable().is_some();
    // 効果は `dwOKEffects` で伝わるため `CFSTR_PREFERREDDROPEFFECT` は供給しない（None）。
    let obj = VirtualFileDataObject::new(fs, entries, move_sources, main_hwnd, allow_move, None);
    let performed = obj.performed_effect.clone();
    let async_started = obj.async_started.clone();
    let data: IDataObject = obj.into();
    let source = crate::presentation::itemviews::drag_source::make_drop_source(right);

    let ok_effects = if allow_move {
        DROPEFFECT_COPY | DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    let mut effect = DROPEFFECT_NONE;
    let _ = unsafe { DoDragDrop(&data, &source, ok_effects, &mut effect) };

    // 非同期転送が採用されたら元削除は EndOperation が遅延実行する（転送中の読み取りと衝突させない）。
    if async_started.load(Ordering::SeqCst) {
        return false;
    }

    // 同期フォールバック: DoDragDrop 復帰時点で転送は完了済み。performed（権威ある通知）を最優先し、
    // 無ければ DoDragDrop の返却効果にフォールバックして move 判定する。
    let performed = performed.load(Ordering::SeqCst);
    let effective = if performed != DROPEFFECT_NONE.0 {
        DROPEFFECT(performed)
    } else {
        effect
    };
    allow_move && effective == DROPEFFECT_MOVE
}

/// 非ローカルソース（クラウド／アーカイブ）の選択エントリを、クリップボードへ載せられる
/// `IDataObject` にする（#874）。中身は D&D（[`run_virtual_file_drag`]）と同じ遅延レンダリングで、
/// 貼り付け側が `CFSTR_FILECONTENTS` を要求した瞬間に [`FileSystem::open_read`] が走る。
///
/// 効果は `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_COPY` 固定。move（カット）を扱わないのは、
/// 遅延レンダリングでは「いつ・何回貼り付けられるか」が確定せず、元削除の契機を定義できない
/// ため（Issue #874 の方針）。`allow_move = false` なので `EndOperation` からの元削除要求も出ない。
pub fn make_virtual_clipboard_data_object(
    fs: Arc<dyn FileSystem>,
    entries: Vec<VirtualEntry>,
) -> IDataObject {
    VirtualFileDataObject::new(
        fs,
        entries,
        // 元削除はしない（コピー固定）ため、削除対象も投函先ウィンドウも持たない。
        Vec::new(),
        HWND::default(),
        false,
        Some(DROPEFFECT_COPY),
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_entry(name: &str, size: u64) -> VirtualEntry {
        VirtualEntry {
            path: PathBuf::from(name),
            rel_name: name.to_string(),
            size,
            is_dir: false,
        }
    }

    #[test]
    fn group_descriptor_layout_matches_count_and_size() {
        let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
        let entries = vec![file_entry("a.txt", 10), file_entry("b.bin", 0x1_0000_0002)];
        let buf = serialize_group_descriptor(&entries);

        // 先頭 4 バイトは cItems、続いて FILEDESCRIPTORW が連続する。
        assert_eq!(buf.len(), 4 + 2 * fd_size);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 2);
    }

    #[test]
    fn descriptor_encodes_size_and_name() {
        let entry = file_entry("hello.txt", 0x1_0000_0005);
        let fd = make_descriptor(&entry);
        let high = fd.nFileSizeHigh;
        let low = fd.nFileSizeLow;
        assert_eq!(high, 1);
        assert_eq!(low, 5);
        let name: String = {
            // packed フィールドへの参照を避けるため配列を丸ごとコピーしてから走査する。
            let chars = fd.cFileName;
            let end = chars.iter().position(|&c| c == 0).unwrap_or(260);
            String::from_utf16_lossy(&chars[..end])
        };
        assert_eq!(name, "hello.txt");
    }

    /// テスト用のデータオブジェクトを作る（中身は引かないので FS は空モックでよい）。
    fn clipboard_object() -> IDataObject {
        use crate::tests::mocks::MockFileSystem;
        make_virtual_clipboard_data_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a.txt", 3)],
        )
    }

    /// `TYMED_HGLOBAL` の形式を `data` から引いて `DWORD` として読む。
    fn read_dword_format(data: &IDataObject, cf: u16) -> Option<u32> {
        let fmt = hglobal_format(cf);
        unsafe {
            let mut medium = data.GetData(&fmt).ok()?;
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            let value = if p.is_null() {
                None
            } else {
                let v = *p;
                let _ = GlobalUnlock(medium.u.hGlobal);
                Some(v)
            };
            ReleaseStgMedium(&mut medium);
            value
        }
    }

    #[test]
    fn clipboard_object_advertises_copy_as_preferred_effect() {
        // クリップボードの貼り付け側は `dwOKEffects` を見られないため、この形式が唯一の手がかり。
        // 仮想データはコピー固定（カットは扱わない）。
        let data = clipboard_object();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_OK);
        assert_eq!(read_dword_format(&data, cf), Some(DROPEFFECT_COPY.0));
    }

    #[test]
    fn drag_object_does_not_advertise_preferred_effect() {
        // D&D は効果を `DoDragDrop` の `dwOKEffects` で伝えるため、この形式は供給しない
        // （供給するとドロップ先が修飾キーより優先して読み、Ctrl / Shift が効かなくなり得る）。
        let data: IDataObject = VirtualFileDataObject::new(
            Arc::new(crate::tests::mocks::MockFileSystem::new(vec![])),
            vec![file_entry("a.txt", 3)],
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_FALSE);
        assert_eq!(read_dword_format(&data, cf), None);
    }

    #[test]
    fn clipboard_object_is_recognized_as_own_virtual_source() {
        // 自インスタンス由来と分かるからこそ、貼り付け側は遅延レンダリングを経由せず
        // 記録済みソースからのクロス FS 転送へ合流できる（#874）。
        assert!(is_own_virtual_source(&clipboard_object()));
    }

    #[test]
    fn directory_descriptor_has_directory_attribute() {
        let entry = VirtualEntry {
            path: PathBuf::from("dir"),
            rel_name: "dir".to_string(),
            size: 0,
            is_dir: true,
        };
        let fd = make_descriptor(&entry);
        let attrs = fd.dwFileAttributes;
        assert_eq!(attrs, FILE_ATTRIBUTE_DIRECTORY.0);
    }
}
