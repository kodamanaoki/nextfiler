//! 選択ローカルパス群からシェル製オブジェクト（`IDataObject` / `IContextMenu` 等）を得る共有ヘルパー。
//! 対象の親フォルダーが揃っているかで 2 つの経路を使い分ける。
//!
//! - [`shell_ui_object_of`]（**同一フォルダ内前提**）: 親フォルダの `IShellFolder` へバインドし、
//!   子（単一階層）の相対 PIDL 群を `GetUIObjectOf` へ渡す Explorer と同じ手順。ファイルマネージャの
//!   ドラッグ元・右クリック対象は常にアクティブペインの現在ディレクトリ＝単一の親フォルダのため、
//!   ドラッグ元（#589, [`super::drag_source`]）とシェルコンテキストメニュー（#797,
//!   [`super::shell_context_menu`]）がこれを共有する。
//! - [`shell_data_object_of`]（**親が揃っていなくてよい**）: 絶対 PIDL 群から `IShellItemArray` を作り
//!   `BindToHandler(BHID_DataObject)` でデータオブジェクトを得る。`pinned://` 一覧のように別々の親の
//!   項目を複数選択し得るクリップボード投入（#872, [`super::clipboard`]）が使う。
//!
//! 逆方向（データオブジェクト → パス群）の [`hdrop_paths`] もここに置く。外部ドロップ
//! （#588, [`super::external_drop_target`]）とクリップボードからの貼り付け（#873,
//! [`super::clipboard`]）が同じ抽出を使う。

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IBindCtx, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, HDROP, ILCreateFromPathW, ILFree, IShellFolder,
    SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder,
};
use windows::core::{Interface, PCWSTR};

/// `IDataObject` から `CF_HDROP` のローカルパス群を取り出す。非ファイルドラッグや取得失敗は空。
///
/// 外部ドロップ（#588）とクリップボードからの貼り付け（#873）が共有する。どちらも入口が
/// `IDataObject`（前者は `IDropTarget::DragEnter` の引数、後者は `OleGetClipboard` の戻り）と
/// いうだけで、以降の扱いは同じ。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。
pub(crate) unsafe fn hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Vec::new();
        };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            paths.push(PathBuf::from(String::from_utf16_lossy(
                &buf[..written as usize],
            )));
        }
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// ワイド文字列（NUL 終端）へ変換する。
pub(crate) fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// 選択ローカルパス群から、**親フォルダーが揃っていなくても** シェル製 `IDataObject` を作る（#872）。
///
/// 各パスの**絶対** PIDL から `SHCreateShellItemArrayFromIDLists` で `IShellItemArray` を作り、
/// `BindToHandler(BHID_DataObject)` でデータオブジェクトを得る。単一の親へバインドする
/// [`shell_ui_object_of`] と違い、`pinned://` 一覧のように別々の親にあるピンを複数選択した場合でも
/// 1 つのデータオブジェクトへまとめられる。全パスが同一親のときも同じ結果（`CF_HDROP` /
/// `Shell IDList Array` を備えたシェル標準のデータオブジェクト）になるため、クリップボード投入は
/// こちらを使う（ドラッグ元 [`super::drag_source`] は Explorer と同一手順を保つため従来どおり
/// [`shell_ui_object_of`]）。失敗時 `None`。
///
/// なお `SHCreateDataObject` に `pidlFolder = NULL` と絶対 PIDL を渡す形は使えない。`apidl` は
/// `pidlFolder` からの**相対** PIDL 前提のため、エラーにはならないがファイル形式を一切持たない
/// 空のデータオブジェクトができてしまう（実測: クリップボードに `CF_HDROP` が載らない）。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。
pub(crate) unsafe fn shell_data_object_of(paths: &[PathBuf]) -> Option<IDataObject> {
    if paths.is_empty() {
        return None;
    }
    unsafe {
        // 絶対 PIDL を集める。1 つでも作れなければ全部解放して諦める。
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let wide = to_wide(p.as_os_str());
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                ok = false;
                break;
            }
            pidls.push(pidl);
        }

        let result = if ok {
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
            SHCreateShellItemArrayFromIDLists(&apidl)
                .ok()
                .and_then(|a| {
                    a.BindToHandler::<Option<&IBindCtx>, IDataObject>(None, &BHID_DataObject)
                        .ok()
                })
        } else {
            None
        };
        for pidl in pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

/// 選択ローカルパス群（同一フォルダ内前提）から、その親フォルダの `IShellFolder` 経由で
/// 子 PIDL 群に対するシェル UI オブジェクト `T`（`IDataObject` / `IContextMenu` 等）を取得する。
/// 失敗時 `None`。
///
/// # Safety
///
/// COM 初期化済みスレッド（本アプリのメイン UI スレッド）から呼ぶこと。`SHGetDesktopFolder` /
/// `BindToObject` / `ParseDisplayName` / `GetUIObjectOf` は COM を要求する。
pub(crate) unsafe fn shell_ui_object_of<T: Interface>(paths: &[PathBuf]) -> Option<T> {
    let parent = paths.first()?.parent()?;
    // 本手順は「単一の親フォルダへバインドし子は basename で解決する」前提のため、選択が複数の親に
    // またがる場合（例: pinned:// の別々の親のピンを複数選択）は成立しない。先頭親に同名項目が
    // あると選択外の項目へ解決され得るため、全パスが同一親であることを検証し、外れたら `None`。
    if !paths.iter().all(|p| p.parent() == Some(parent)) {
        return None;
    }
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
            psf.GetUIObjectOf::<T>(HWND(std::ptr::null_mut()), &apidl, None)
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
