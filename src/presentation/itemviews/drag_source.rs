//! Nextfiler → 外部（Explorer 等）ドラッグ（#589）。
//!
//! 選択ローカルファイルを `CF_HDROP` で提供する [`FileDataObject`]（`IDataObject`）と、
//! ドラッグ継続・フィードバックを OS 既定へ委譲する [`FileDropSource`]（`IDropSource`）を実装する。
//! [`run_file_drag`] が `DoDragDrop` を起動し、戻り値の `DROPEFFECT` と最適化 move 通知
//! （`CFSTR_PERFORMEDDROPEFFECT`）から、move 完了時に元ファイルを削除すべきか（`true`）を返す。
//!
//! `CF_HDROP` は物理パス前提のため、ソースはローカル FS 限定（呼び出し側で保証する）。クラウド／
//! アーカイブからの外部ドラッグ（遅延レンダリング）は #585 スコープ外。
//!
//! 内部（Nextfiler 自身のビュー）へのドロップは Phase 2（#588）の登録済み `IDropTarget` が処理し、
//! move でも `DROPEFFECT_COPY` を返すため、本モジュールの元削除（move 判定）とは二重にならない。

use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::rc::Rc;
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
    OLE_E_ADVISENOTSUPPORTED, POINT, S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject, IDataObject_Impl, IEnumFORMATETC,
    IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop,
    IDropSource, IDropSource_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Shell::{DROPFILES, SHCreateStdEnumFmtEtc};
use windows::core::{BOOL, HRESULT, Ref, implement, w};

/// `CF_HDROP` のみを提供する最小 `IDataObject`。`DROPFILES` blob を一度だけ構築して保持し、
/// `GetData` の都度それを新しい `HGLOBAL` へ複製して返す（OLE 規約：呼び出し側が解放する）。
/// `SetData` はドロップ先が書き込む `CFSTR_PERFORMEDDROPEFFECT`（最適化 move 通知）だけを捕捉する。
#[implement(IDataObject)]
struct FileDataObject {
    /// `DROPFILES` ヘッダ + 二重 NUL 終端のワイド文字列群（CF_HDROP の HGLOBAL 内容）。
    blob: Vec<u8>,
    /// ドロップ先が `SetData` で通知した実効果（最適化 move 判定用）。呼び出し側と共有する。
    performed: Rc<RefCell<Option<DROPEFFECT>>>,
    /// `CFSTR_PERFORMEDDROPEFFECT` の登録クリップボード形式 ID。
    cf_performed: u16,
}

impl FileDataObject {
    fn new(paths: &[impl AsRef<Path>], performed: Rc<RefCell<Option<DROPEFFECT>>>) -> Self {
        let cf_performed = unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) } as u16;
        Self {
            blob: build_dropfiles_blob(paths),
            performed,
            cf_performed,
        }
    }
}

/// `CF_HDROP` を表す `FORMATETC`（HGLOBAL / DVASPECT_CONTENT）。
fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// 選択パス群から `DROPFILES` blob（ヘッダ + ワイド文字列リスト + 二重 NUL 終端）を作る。
fn build_dropfiles_blob(paths: &[impl AsRef<Path>]) -> Vec<u8> {
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.as_ref().as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0); // 二重 NUL 終端

    let header = std::mem::size_of::<DROPFILES>();
    let mut blob = vec![0u8; header + list.len() * 2];
    // SAFETY: blob は header バイト以上確保済み。DROPFILES は #[repr(C)] でアラインも満たす。
    unsafe {
        let df = blob.as_mut_ptr() as *mut DROPFILES;
        (*df).pFiles = header as u32;
        (*df).pt = POINT { x: 0, y: 0 };
        (*df).fNC = BOOL(0);
        (*df).fWide = BOOL(1);
        std::ptr::copy_nonoverlapping(
            list.as_ptr() as *const u8,
            blob.as_mut_ptr().add(header),
            list.len() * 2,
        );
    }
    blob
}

impl IDataObject_Impl for FileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let fmt = unsafe { &*pformatetcin };
        if fmt.cfFormat != CF_HDROP.0 || fmt.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            return Err(DV_E_FORMATETC.into());
        }
        unsafe {
            let hglobal = GlobalAlloc(GHND, self.blob.len())?;
            let ptr = GlobalLock(hglobal) as *mut u8;
            if ptr.is_null() {
                return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
            }
            std::ptr::copy_nonoverlapping(self.blob.as_ptr(), ptr, self.blob.len());
            let _ = GlobalUnlock(hglobal);
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(DV_E_FORMATETC.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        let fmt = unsafe { &*pformatetc };
        if fmt.cfFormat == CF_HDROP.0 && fmt.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        // ターゲットの正規化は不要。ptd を null にして「入力と同一」を返す。
        unsafe {
            (*pformatetcout).ptd = std::ptr::null_mut();
        }
        windows::Win32::Foundation::DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> windows::core::Result<()> {
        let fmt = unsafe { &*pformatetc };
        // ドロップ先が通知する実効果（最適化 move のとき DROPEFFECT_NONE）を捕捉する。
        if fmt.cfFormat == self.cf_performed && fmt.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            unsafe {
                let medium = &*pmedium;
                let p = GlobalLock(medium.u.hGlobal) as *const u32;
                if !p.is_null() {
                    *self.performed.borrow_mut() = Some(DROPEFFECT(*p));
                    let _ = GlobalUnlock(medium.u.hGlobal);
                }
            }
        }
        if frelease.as_bool() {
            unsafe {
                ReleaseStgMedium(&mut *(pmedium as *mut STGMEDIUM));
            }
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection as i32 == DATADIR_GET.0 {
            unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
        } else {
            Err(windows::Win32::Foundation::E_NOTIMPL.into())
        }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<'_, windows::Win32::System::Com::IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// 継続判定とフィードバックを OS 既定へ委譲する `IDropSource`。
#[implement(IDropSource)]
struct FileDropSource;

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
            // 左ボタンが離されたらドロップ確定。
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        // カーソル（コピー／移動／禁止）は OS 既定に任せる。
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 選択ローカルパス群で `DoDragDrop` を起動する（モーダル）。戻り値は「move 完了につき元ファイルを
/// 削除すべきか」。
///
/// 実効果の判定は `CFSTR_PERFORMEDDROPEFFECT`（ターゲットが `SetData` で実結果を source に伝える
/// 権威ある経路）を最優先する。`DoDragDrop` の返却 `effect` は実結果として信頼できない（ターゲットが
/// 実際は COPY を行っても MOVE が返り得る）ため、通知があればそれを採用し、無いときだけ返却 `effect`
/// にフォールバックする。`MOVE`（通常 move＝ターゲットがコピー済みで source 削除が必要）のときだけ
/// `true`。`NONE`（最適化 move＝ターゲットが元削除済み）/ `COPY` は削除しない（誤削除＝データ損失を防ぐ）。
/// 内部（Nextfiler）へのドロップは `IDropTarget` が `COPY` を返すため `false`。
pub fn run_file_drag(paths: &[impl AsRef<Path>]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let performed = Rc::new(RefCell::new(None));
    let data: IDataObject = FileDataObject::new(paths, performed.clone()).into();
    let source: IDropSource = FileDropSource.into();

    let mut effect = DROPEFFECT_NONE;
    let hr = unsafe {
        DoDragDrop(
            &data,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
            &mut effect,
        )
    };

    let effective = (*performed.borrow()).unwrap_or(effect);
    hr == DRAGDROP_S_DROP && effective == DROPEFFECT_MOVE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DROPFILES` blob がヘッダ（pFiles オフセット・fWide）＋ NUL 区切り＋二重 NUL 終端の
    /// ワイド文字列群になっていること。
    #[test]
    fn dropfiles_blob_layout() {
        let blob = build_dropfiles_blob(&[r"C:\a.txt", r"C:\bb.txt"]);
        let header = std::mem::size_of::<DROPFILES>();

        // DROPFILES は packed のため、参照を取らず read_unaligned でコピーし、各フィールドも
        // 値コピーしてから検査する（packed フィールドへの参照は UB）。
        let df = unsafe { std::ptr::read_unaligned(blob.as_ptr() as *const DROPFILES) };
        let (pfiles, fwide, fnc) = (df.pFiles, df.fWide, df.fNC);
        assert_eq!(pfiles as usize, header);
        assert_eq!(fwide.0, 1);
        assert_eq!(fnc.0, 0);

        // ヘッダ以降をワイド文字列として復元する。
        let tail = &blob[header..];
        let wide: Vec<u16> = tail
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let expected: Vec<u16> = "C:\\a.txt\0C:\\bb.txt\0\0".encode_utf16().collect();
        assert_eq!(wide, expected);
    }
}
