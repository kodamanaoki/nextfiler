//! 選択ローカルパス群（**同一フォルダ内前提**）を親フォルダの `IShellFolder` へバインドし、
//! 子（単一階層）の相対 PIDL 群に対するシェル UI オブジェクト（`IDataObject` / `IContextMenu` 等）を
//! `GetUIObjectOf` で取得する共有ヘルパー。
//!
//! ファイルマネージャのドラッグ元・右クリック対象は常にアクティブペインの現在ディレクトリ＝単一の
//! 親フォルダのため、親フォルダにバインドして子（単一階層）の PIDL を `GetUIObjectOf` へ渡す
//! Explorer と同じ手順で得る。ドラッグ元（#589, [`super::drag_source`]）とシェルコンテキストメニュー
//! （#797, [`super::shell_context_menu`]）が同一手順を共有する。

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, IShellFolder, SHGetDesktopFolder};
use windows::core::{Interface, PCWSTR};

/// ワイド文字列（NUL 終端）へ変換する。
pub(crate) fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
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
