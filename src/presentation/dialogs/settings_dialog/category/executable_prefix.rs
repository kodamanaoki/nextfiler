//! 「コマンドラインの前置き」を入力させるパネルの共通部（#855 / #1490）。
//!
//! ビューアー（`V`）とエディター（`E`）は**同じ規約**で登録する——前置きをそのまま先頭へ置き、
//! 末尾へ引用符付きの対象パスを足す（[`external_app_launch`](crate::infrastructure::external_app_launch)）。
//! したがって設定 UI 側でも「参照…」で選んだパスの扱いと、入力欄の読み取りは同じでなければ
//! ならない。**片方だけ引用の規則が変わると、`V` では動く書き方が `E` では動かない**という
//! 利用者に説明の付かない差になる。拡張子別の振り分け（#1358 / #1384）も同じ規約に乗る。
//!
//! ここに置くのは規約に属するものだけで、レイアウトやコントロール id は各パネルが持つ。
//!
//! 可視性が `pub(crate)` なのは、振り分け 1 件を編集するモーダル（#1384 / #1358）
//! （[`launch_rule_edit_dialog`](crate::presentation::dialogs::launch_rule_edit_dialog)）が
//! `category` の外にあるため。3 つ目の写しを作ると、上で書いた「片方だけ規則が変わる」が
//! ダイアログと設定パネルの間で起きる。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
use windows::core::w;

/// 「参照…」で選んだパスを入力欄へ差し込む形にする。
///
/// 前置きは起動時に**そのまま**コマンドラインの先頭へ置かれる（引数付きの登録を通すため）
/// ので、空白を含むパスは引用符で囲んでおかないと実行ファイル名が途中で切れる。既に引用済み
/// のものを二重に囲まないよう、`"` で始まる値はそのまま返す。
pub(crate) fn quote_if_needed(path: &str) -> String {
    if path.starts_with('"') || !path.contains(' ') {
        path.to_string()
    } else {
        format!("\"{path}\"")
    }
}

/// 実行ファイルを選ぶファイルオープンダイアログ。キャンセルは `None`。
///
/// `title` は呼び出し側が解決済みの文言を渡す（ビューアーとエディターで別のキー）。
/// フィルターの綴りは規約側の話なので共有する。
pub(crate) fn browse_executable(parent: HWND, title: &str) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // フィルターの表示名は i18n、パターンはリテラル。`SetFileTypes` は文字列を借用するだけ
    // なので、`Show` を抜けるまで生存させる必要がある（先に落ちると表示が壊れる）。
    let exe_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-exe")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let all_label: Vec<u16> = crate::fl!("settings-executable-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let filters = [
            // 載せるのは `CreateProcessW` が契約として実行を保証する実行イメージだけ
            // （`.bat` / `.cmd` を含めない理由は `external_app_launch` のモジュールドキュメント）。
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(exe_label.as_ptr()),
                pszSpec: w!("*.exe;*.com"),
            },
            COMDLG_FILTERSPEC {
                pszName: windows::core::PCWSTR(all_label.as_ptr()),
                pszSpec: w!("*.*"),
            },
        ];

        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

/// エディットのテキストを前後の空白を落として読み取る。空欄は空文字列。
///
/// 間の空白は引数の区切りなので残す。空欄を `None` ではなく空文字列で返すのは、
/// 呼び出し側が「消した」ことを config へ明示的に書き出せるようにするため。
pub(crate) fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「参照…」で選んだパスは、必要なときだけ引用符で囲む。
    ///
    /// 囲まないと空白を含むパスの実行ファイル名が途中で切れ、二重に囲むと今度は
    /// `""C:\…""` になって解決できない。既に囲まれている値はそのまま返す。
    #[test]
    fn browsed_paths_are_quoted_only_when_needed() {
        // (説明, 選んだ値, 入力欄へ入る値)
        let cases = [
            (
                "空白を含むパスは囲む",
                r"C:\Program Files\Viewer\viewer.exe",
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
            (
                "空白が無ければそのまま",
                r"C:\tools\viewer.exe",
                r"C:\tools\viewer.exe",
            ),
            (
                "既に囲まれていれば二重にしない",
                r#""C:\Program Files\Viewer\viewer.exe""#,
                r#""C:\Program Files\Viewer\viewer.exe""#,
            ),
        ];

        for (desc, picked, expected) in cases {
            assert_eq!(quote_if_needed(picked), expected, "{desc}");
        }
    }
}
