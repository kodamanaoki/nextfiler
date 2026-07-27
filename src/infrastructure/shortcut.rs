//! Windows ショートカット（`.lnk`）の生成（#590）と参照先の解決（#1054）。
//!
//! [`ShortcutResolver`] の実装（[`NativeShortcutResolver`]）はリンクファイル全般の入口でもあり、
//! `.url`（インターネットショートカット、#1055）は
//! [`crate::infrastructure::internet_shortcut`] へ振り分ける。
//!
//! `IShellLinkW` で対象パスを指す `.lnk` を作り、`IPersistFile::Save` で保存する。逆向きに
//! `IPersistFile::Load` + `IShellLinkW::Resolve` で既存の `.lnk` が指す先を読み取る。COM
//! （アパートメントスレッド）初期化済みのスレッドから呼ぶこと（ジョブ実行スレッドは `ComGuard`
//! で初期化済み、UI スレッドは `OleInitialize` 済み）。ローカル物理パス専用（クラウド／アーカイブ
//! の URL 形パスは不可）。

use crate::domain::error::AppError;
use crate::domain::shortcut::{ShortcutResolver, ShortcutTarget};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SLGP_UNCPRIORITY, SLR_NO_UI, SLR_NOUPDATE, ShellLink,
};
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

/// `IShellLinkW::Resolve` に渡すタイムアウト（ミリ秒）。
///
/// `SLR_NO_UI` は上位 16bit をタイムアウトとして解釈し、0 なら既定の 3000ms になる。解決は
/// 背景ジョブで走るので UI は止まらないが、応答しない参照先で待ち続けても得るものは無いため
/// 短めに切る。
const RESOLVE_TIMEOUT_MS: u32 = 1000;

/// `GetPath` 用バッファ長。`.lnk` が保持する参照先は実質 `MAX_PATH` 止まりだが、
/// 長い UNC パスに備えて広めに取る（`GetPath` は `cch` を超えて書かない）。
const PATH_BUF_LEN: usize = 1024;

/// リンクファイルの [`ShortcutResolver`] 実装。`.lnk` は `IShellLinkW`（#1054）、`.url` は
/// INI テキストの読み取り（#1055）へ振り分ける。
///
/// 参照先の実体確認（`std::fs::metadata`）やリンクファイルの読み取りを含むため、応答しない
/// ネットワーク共有では長時間ブロックしうる。UI スレッドではなく背景ジョブから呼ぶこと。
pub struct NativeShortcutResolver;

impl ShortcutResolver for NativeShortcutResolver {
    fn resolve(&self, link_path: &Path) -> ShortcutTarget {
        let is_url = link_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("url"));
        if is_url {
            crate::infrastructure::internet_shortcut::resolve_internet_shortcut(link_path)
        } else {
            resolve_shortcut(link_path)
        }
    }
}

/// `lnk_path` が指す `.lnk` の参照先を解決する（#1054）。
///
/// `Resolve` には **`SLR_NO_UI` が必須**。付けないと参照先が見つからないときにシェルの修復
/// ダイアログが出て、UI スレッドが操作待ちで固まる。`SLR_NOUPDATE` は追跡情報の書き戻しによる
/// `.lnk` の更新を避けるため。
///
/// `GetPath` は名前空間項目を指す `.lnk` に対して S_FALSE（＝成功扱い）で空文字を返すので、
/// HRESULT ではなくバッファの内容で判定する。
///
/// ディレクトリ／ファイル／リンク切れの判定は **`Resolve` の戻り値ではなく参照先の実体**で行う。
/// `Resolve` は追跡による参照先の更新が仕事で、失敗しても `GetPath` は保存済みのパスを返す。
/// 戻り値で切ると、追跡が効かなかっただけで実体はある `.lnk` をリンク切れ扱いして開けなくなる。
pub fn resolve_shortcut(lnk_path: &Path) -> ShortcutTarget {
    let Some(target) = read_link_target(lnk_path) else {
        return ShortcutTarget::Unresolved;
    };
    match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => ShortcutTarget::Directory(target),
        Ok(_) => ShortcutTarget::File,
        Err(_) => ShortcutTarget::Broken(target.display().to_string()),
    }
}

/// `.lnk` が指す参照先パスを読む。`.lnk` として読めない場合とパスを持たない場合は `None`。
fn read_link_target(lnk_path: &Path) -> Option<PathBuf> {
    let lnk_w = wide(lnk_path.as_os_str());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        // 読み取り専用で開く。`.lnk` でないファイルはここで失敗する。
        persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).ok()?;

        // 参照先が移動していれば追跡して更新する。失敗しても保存済みのパスは読めるので無視する。
        let flags = (SLR_NO_UI.0 | SLR_NOUPDATE.0) as u32 | (RESOLVE_TIMEOUT_MS << 16);
        let _ = link.Resolve(HWND::default(), flags);

        let mut buf = vec![0u16; PATH_BUF_LEN];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_UNCPRIORITY.0 as u32)
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            // 名前空間項目（「コントロール パネル」等）を指す `.lnk`。パスが無いので判定できない。
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    /// テストスレッドで COM を初期化して `f` を実行する（既に初期化済みなら S_FALSE で無害）。
    fn with_com<T>(f: impl FnOnce() -> T) -> T {
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let result = f();
            if initialized {
                CoUninitialize();
            }
            result
        }
    }

    #[test]
    fn creates_lnk_file_pointing_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        with_com(|| {
            let r = create_shortcut(&target, &lnk);
            assert!(r.is_ok(), "create_shortcut failed: {r:?}");
            assert!(lnk.exists(), ".lnk が作成されていない");
        });
    }

    /// 作成 → 解決のラウンドトリップ。ファイル参照先は `File`（＝解決後のパスではなく
    /// `.lnk` 自体を実行させるため、パスを返さない）。
    #[test]
    fn resolves_shortcut_to_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("target.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            assert_eq!(resolve_shortcut(&lnk), ShortcutTarget::File);
        });
    }

    /// ディレクトリ参照先は解決後のパスつきで返る（ペイン内遷移の宛先になる）。
    #[test]
    fn resolves_shortcut_to_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub");
        std::fs::create_dir(&target).unwrap();
        let lnk = dir.path().join("sub - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            match resolve_shortcut(&lnk) {
                ShortcutTarget::Directory(resolved) => {
                    // シェルは大文字小文字を正規化しうるので比較は正規化後のパスで行う。
                    assert_eq!(
                        resolved.canonicalize().unwrap(),
                        target.canonicalize().unwrap()
                    );
                }
                other => panic!("ディレクトリ参照先として解決されるべき: {other:?}"),
            }
        });
    }

    /// 参照先を消した `.lnk` は `Broken`。呼び出し側がシェルへ渡さずに通知できるよう、
    /// `Unresolved`（＝従来経路へフォールバック）とは区別する。
    #[test]
    fn resolves_broken_shortcut_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("gone.txt");
        std::fs::write(&target, b"hi").unwrap();
        let lnk = dir.path().join("gone.txt - shortcut.lnk");

        with_com(|| {
            create_shortcut(&target, &lnk).expect("create_shortcut failed");
            std::fs::remove_file(&target).unwrap();
            match resolve_shortcut(&lnk) {
                ShortcutTarget::Broken(shown) => {
                    assert!(
                        shown.contains("gone.txt"),
                        "通知に出す参照先パスを含むべき: {shown}"
                    );
                }
                other => panic!("リンク切れとして解決されるべき: {other:?}"),
            }
        });
    }

    /// リゾルバーは拡張子で `.lnk` と `.url` を振り分ける（#1055）。`.url` を `IShellLinkW` へ
    /// 渡すと必ず `Load` で失敗し、クラウドの `.url` が永久に開けなくなる。
    #[test]
    fn dispatches_url_files_to_internet_shortcut_reader() {
        let dir = tempfile::tempdir().unwrap();
        let url_file = dir.path().join("team.url");
        std::fs::write(
            &url_file,
            "[InternetShortcut]\r\nURL=https://www.dropbox.com/home/Projects\r\n",
        )
        .unwrap();

        with_com(|| {
            assert!(
                matches!(
                    NativeShortcutResolver.resolve(&url_file),
                    ShortcutTarget::Location(_)
                ),
                "`.url` は INI 読み取りへ振り分けられるべき"
            );
        });
    }

    /// `.lnk` でないファイルや存在しないパスは `Unresolved`（＝従来経路へフォールバック）。
    #[test]
    fn resolves_non_shortcut_as_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let not_lnk = dir.path().join("plain.txt");
        std::fs::write(&not_lnk, b"not a shortcut").unwrap();

        with_com(|| {
            assert_eq!(resolve_shortcut(&not_lnk), ShortcutTarget::Unresolved);
            assert_eq!(
                resolve_shortcut(&dir.path().join("missing.lnk")),
                ShortcutTarget::Unresolved
            );
        });
    }
}
