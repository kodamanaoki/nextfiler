//! Windows ショートカット（`.lnk`）の生成（#590）。
//!
//! `IShellLinkW` で対象パスを指す `.lnk` を作り、`IPersistFile::Save` で保存する。COM（アパートメント
//! スレッド）初期化済みのスレッドから呼ぶこと（ジョブ実行スレッドは `ComGuard` で初期化済み、UI
//! スレッドは `OleInitialize` 済み）。ローカル物理パス専用（クラウド／アーカイブの URL 形パスは不可）。

use crate::domain::error::AppError;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR};

/// NUL 終端のワイド文字列へ変換する。
fn wide(s: &OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// `target` を指すショートカット `.lnk` を `lnk_path` に作成する。作業ディレクトリは対象の親へ設定する。
pub fn create_shortcut(target: &Path, lnk_path: &Path) -> Result<(), AppError> {
    let target_w = wide(target.as_os_str());
    let lnk_w = wide(lnk_path.as_os_str());
    let to_err =
        |e: windows::core::Error| AppError::InternalError(format!("ショートカット作成失敗: {e}"));
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(to_err)?;
        link.SetPath(PCWSTR(target_w.as_ptr())).map_err(to_err)?;
        if let Some(parent) = target.parent() {
            let dir_w = wide(parent.as_os_str());
            let _ = link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()));
        }
        let persist: IPersistFile = link.cast().map_err(to_err)?;
        persist.Save(PCWSTR(lnk_w.as_ptr()), true).map_err(to_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    #[test]
    fn creates_lnk_file_pointing_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        unsafe {
            // テストスレッドで COM を初期化（既に初期化済みなら S_FALSE で無害）。
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let r = create_shortcut(&target, &lnk);
            assert!(r.is_ok(), "create_shortcut failed: {r:?}");
            assert!(lnk.exists(), ".lnk が作成されていない");
            if initialized {
                CoUninitialize();
            }
        }
    }
}
