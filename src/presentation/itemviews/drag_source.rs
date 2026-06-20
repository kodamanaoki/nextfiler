//! Nextfiler → 外部（Explorer 等）／別ペインへのドラッグ（#589, #590）。
//!
//! ドラッグ元（アクティブペインの現在ディレクトリ）の `IShellFolder` から選択ファイルの
//! **シェル製 `IDataObject`** を取得し（`GetUIObjectOf`）、`SHDoDragDrop` で起動する。シェル製の
//! データオブジェクトは Explorer と同一の挙動（`CF_HDROP` / `Shell IDList Array` / ドラッグ画像
//! プロトコル）を満たすため、`IDropTargetHelper` による OS 標準ドラッグ画像（アイコン＋ファイル名の
//! 半透明ゴースト）がドロップ先ビュー切り替え（別ペイン・ビュー外再入）を跨いでも正しく描画される。
//!
//! 継続判定・フィードバックは [`FileDropSource`]（`IDropSource`）で OS 既定へ委譲する。`SHDoDragDrop`
//! の戻り `DROPEFFECT` と最適化 move 通知（`CFSTR_PERFORMEDDROPEFFECT`）から、move 完了時に元
//! ファイルを削除すべきか（`true`）を返す。
//!
//! 本モジュール（シェル製 `IDataObject` / `CF_HDROP`）はローカル FS 限定（呼び出し側
//! `drag_source_local_paths` で保証）。クラウド／アーカイブ等の非ローカルは遅延レンダリングの
//! 独自 `IDataObject`（[`super::virtual_data_object`], #597）で外部・内部ドロップを処理する。
//!
//! 内部（Nextfiler 自身のビュー）へのドロップは Phase 2（#588）の登録済み `IDropTarget` が処理し、
//! move でも `DROPEFFECT_COPY` を返すため、本モジュールの元削除（move 判定）とは二重にならない。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, S_OK,
};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource, IDropSource_Impl,
    ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, IShellFolder, SHDoDragDrop, SHGetDesktopFolder,
};
use windows::core::{BOOL, HRESULT, PCWSTR, implement, w};

/// 継続判定とフィードバックを OS 既定へ委譲する `IDropSource`。`release_mask` は「離されたらドロップ
/// 確定」とするボタン（左ドラッグ＝`MK_LBUTTON` / 右ドラッグ＝`MK_RBUTTON`, #590）。
#[implement(IDropSource)]
struct FileDropSource {
    release_mask: u32,
}

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & self.release_mask == 0 {
            // 起動ボタン（左 or 右）が離されたらドロップ確定。
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        // カーソル（コピー／移動／禁止）とドラッグ画像は OS／シェルヘルパーに任せる。
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 起動ボタン（左 or 右）の解放でドロップ確定する [`FileDropSource`] を `IDropSource` として作る。
/// 仮想ファイルドラッグ（#597, [`super::virtual_data_object`]）も同じ継続判定を共有する。
pub(crate) fn make_drop_source(right: bool) -> IDropSource {
    let release_mask = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
    FileDropSource { release_mask }.into()
}

/// ワイド文字列（NUL 終端）へ変換する。
fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// 選択ローカルパス群（同一フォルダ内前提）から、その親フォルダの `IShellFolder` 経由で
/// シェル製 `IDataObject` を作る。失敗時 `None`。
///
/// ファイルマネージャのドラッグ元は常にアクティブペインの現在ディレクトリ＝単一の親フォルダのため、
/// 親フォルダにバインドして子（単一階層）の PIDL を `GetUIObjectOf` に渡す Explorer と同じ手順で得る。
fn create_shell_data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    let parent = paths[0].parent()?;
    let parent_wide = to_wide(parent.as_os_str());
    unsafe {
        let desktop = SHGetDesktopFolder().ok()?;
        let parent_pidl = ILCreateFromPathW(PCWSTR(parent_wide.as_ptr()));
        if parent_pidl.is_null() {
            return None;
        }
        let bound = desktop.BindToObject::<_, IShellFolder>(parent_pidl, None);
        ILFree(Some(parent_pidl));
        let psf = bound.ok()?;

        // 子（ファイル名・単一階層）の相対 PIDL を集める。
        let mut child_pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let Some(name) = p.file_name() else {
                ok = false;
                break;
            };
            let name_wide = to_wide(name);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let r = psf.ParseDisplayName(
                HWND(std::ptr::null_mut()),
                None,
                PCWSTR(name_wide.as_ptr()),
                None,
                &mut pidl,
                std::ptr::null_mut(),
            );
            if r.is_err() || pidl.is_null() {
                ok = false;
                break;
            }
            child_pidls.push(pidl);
        }

        let result = if ok && !child_pidls.is_empty() {
            let apidl: Vec<*const ITEMIDLIST> =
                child_pidls.iter().map(|p| *p as *const _).collect();
            psf.GetUIObjectOf::<IDataObject>(HWND(std::ptr::null_mut()), &apidl, None)
                .ok()
        } else {
            None
        };
        for pidl in child_pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

/// ドロップ先が `SetData` で通知した実効果（`CFSTR_PERFORMEDDROPEFFECT`）を読み取る。最適化 move の
/// ときは `DROPEFFECT_NONE`（ターゲットが元削除済み）。取得できなければ `None`。
fn read_performed_effect(data: &IDataObject) -> Option<DROPEFFECT> {
    let cf = unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let val = if p.is_null() {
            None
        } else {
            let v = Some(DROPEFFECT(*p));
            let _ = GlobalUnlock(medium.u.hGlobal);
            v
        };
        ReleaseStgMedium(&mut medium);
        val
    }
}

/// 選択ローカルパス群で `SHDoDragDrop` を起動する（モーダル）。戻り値は「move 完了につき元ファイルを
/// 削除すべきか」。
///
/// 実効果の判定は `CFSTR_PERFORMEDDROPEFFECT`（ターゲットが `SetData` で実結果を source に伝える
/// 権威ある経路）を最優先し、無いときだけ `SHDoDragDrop` の返却 `DROPEFFECT` にフォールバックする。
/// `MOVE`（通常 move＝ターゲットがコピー済みで source 削除が必要）のときだけ `true`。`NONE`（最適化
/// move＝ターゲットが元削除済み・またはキャンセル）／ `COPY` は削除しない（誤削除＝データ損失を防ぐ）。
/// 内部（Nextfiler）へのドロップは `IDropTarget` が `COPY` を返すため `false`。
pub fn run_file_drag(hwnd: HWND, paths: &[impl AsRef<Path>], right: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    let pathbufs: Vec<PathBuf> = paths.iter().map(|p| p.as_ref().to_path_buf()).collect();
    let Some(data) = create_shell_data_object(&pathbufs) else {
        return false;
    };
    // 右ボタンドラッグなら右ボタン解放でドロップ確定。ドロップ先がメニュー（コピー/移動/ショートカット）
    // を出す（外部は Explorer、Nextfiler は ExternalDropTarget が表示, #590）。
    let release_mask = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
    let source: IDropSource = FileDropSource { release_mask }.into();

    let Ok(effect) = (unsafe {
        SHDoDragDrop(
            Some(hwnd),
            &data,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        )
    }) else {
        return false;
    };

    let effective = read_performed_effect(&data).unwrap_or(effect);
    effective == DROPEFFECT_MOVE
}
