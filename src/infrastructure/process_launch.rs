//! 外部プロセスを起動する共通部（#867 で #855 / #877 から抽出）。
//!
//! 「登録されたアプリを起動する」経路は 3 つある——ビューア（`V`、#855）・ターミナル
//! （#877）・ユーザー定義外部コマンド（`Shift+X`、#867）。どれも同じ 2 つの決めごとに
//! 従うため、コマンドラインの引用とプロセス生成をここへ集約する。各モジュールは
//! 「何を起動するか」だけを持つ。
//!
//! # 1. `CreateProcessW` を直接呼ぶ
//!
//! - **`std::process::Command`**: 標準ハンドルを継承させるため、NextFiler をコンソールから
//!   起動していると（`cargo run` 等）子プロセスの入出力が起動元の端末へ流れ込む
//!   （#877 で A/B 実測）。
//! - **`ShellExecuteW`**: 何も起動できなかった場合でも 32 より大きい値（＝成功）を返すことが
//!   あり、起動できたかどうかの判断材料にならない。登録内容の打ち間違いを利用者へ返す
//!   経路なので、失敗が失敗として返ることが要る。
//!
//! `lpApplicationName` は常に `None`。実行ファイルの検索を OS に任せると、PATH 上の名前だけの
//! 登録（`notepad.exe`）もアプリ実行エイリアス（`wt.exe`）も解決される。
//!
//! # 2. コマンドラインは UTF-16 のまま組み立てる
//!
//! Windows のファイル名は妥当な UTF-16 とは限らない（未対のサロゲートを含みうる）。
//! `to_string_lossy()` を挟むと U+FFFD へ置換され、**存在しない別のパス**が起動先へ渡る
//! （起動自体は成功するので失敗にすら見えない）。パスは [`push_quoted`] / [`to_wide`] で
//! `OsStr` から直接 `Vec<u16>` へ載せる。

use std::ffi::OsStr;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR};

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// Win32 の引用規則で引数 1 個を囲んで `out` へ足す。
///
/// 閉じ引用符の直前の `\` は引用符をエスケープしてしまうため、そこだけ倍にする
/// （`C:\` → `"C:\\"`）。これを怠るとドライブ直下や末尾が `\` のパスで
/// `CommandLineToArgvW` が引用符を食べ、起動先へ壊れたパス（`C:"`）が渡る。
pub fn push_quoted(out: &mut Vec<u16>, value: &OsStr) {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = value.encode_wide().collect();
    let trailing = wide.iter().rev().take_while(|&&c| c == BACKSLASH).count();

    out.push(QUOTE);
    out.extend_from_slice(&wide);
    out.extend(std::iter::repeat_n(BACKSLASH, trailing));
    out.push(QUOTE);
}

/// ワイド文字列（NUL 終端）へ変換する。`String` を経由しないので、妥当な UTF-16 でない
/// ファイル名も欠落しない。
pub fn to_wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// NUL 終端の `command_line` でプロセスを起動し、待たずに戻る。
///
/// `working_dir` は NUL 終端のワイド文字列（`None` なら NextFiler と同じ作業ディレクトリ）。
/// `flags` は経路ごとの差で、コンソールアプリを起動するターミナル（#877）だけが
/// `CREATE_NEW_CONSOLE` を渡す——GUI アプリ前提の経路に付けると、起動のたびに空の
/// コンソールウィンドウが出る。
///
/// ハンドルは継承させない（`bInheritHandles = false`）。起動したアプリはユーザーが閉じるまで
/// 生きるので終了は待たず、こちらが持つハンドルだけ閉じる（閉じないとプロセスオブジェクトが
/// 終了後も解放されない）。
pub fn spawn_detached(
    command_line: &mut [u16],
    working_dir: Option<&[u16]>,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<()> {
    debug_assert_eq!(command_line.last(), Some(&0), "コマンドラインは NUL 終端");
    debug_assert!(
        working_dir.is_none_or(|dir| dir.last() == Some(&0)),
        "作業ディレクトリは NUL 終端"
    );

    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: 2 つのワイド文字列は NUL 終端で、呼び出し中は生存している（`CreateProcessW` は
    //         コマンドラインバッファを書き換えることがあるため可変で渡す）。
    //         `lpApplicationName` は `None`（PATH 解決を OS へ委ねる）。
    let result = unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            working_dir.map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
            &startup_info,
            &mut process_info,
        )
    };

    if result.is_ok() {
        // SAFETY: 成功時にだけ返る、まだ閉じていない有効なハンドル。
        unsafe {
            let _ = CloseHandle(process_info.hProcess);
            let _ = CloseHandle(process_info.hThread);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn quoted(path: &str) -> String {
        let mut out = Vec::new();
        push_quoted(&mut out, Path::new(path).as_os_str());
        String::from_utf16(&out).expect("妥当な UTF-16")
    }

    /// 末尾の `\` は倍にして閉じ引用符を守る。`"C:\"` のままでは `CommandLineToArgvW` が
    /// 引用符をエスケープ済みとみなし、起動先へ `C:"` が渡る。
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\dir\"), r#""C:\dir\\""#);
        // 途中の `\` はそのまま。
        assert_eq!(quoted(r"C:\dir\a.txt"), r#""C:\dir\a.txt""#);
        // UNC の先頭 `\\` は閉じ引用符の直前ではないので倍にしない（倍にすると別のパス）。
        assert_eq!(quoted(r"\\server\share\a.txt"), r#""\\server\share\a.txt""#);
    }

    /// 妥当な UTF-16 でないファイル名（未対のサロゲート）も欠落させない。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、起動先には**存在しない
    /// 別のファイル**が渡る（起動はするので、失敗にすら見えない）。
    #[test]
    fn lone_surrogates_survive_quoting_and_conversion() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>.txt`
        let raw = [
            0x0043, 0x003A, 0x005C, 0xD800, 0x002E, 0x0074, 0x0078, 0x0074,
        ];
        let path = OsString::from_wide(&raw);

        let mut quoted = Vec::new();
        push_quoted(&mut quoted, &path);
        let mut expected = vec![QUOTE];
        expected.extend_from_slice(&raw);
        expected.push(QUOTE);
        assert_eq!(quoted, expected);
        assert!(!quoted.contains(&0xFFFD), "置換文字が混ざってはいけない");

        let wide = to_wide(&path);
        assert_eq!(wide.last(), Some(&0), "NUL 終端であること");
        assert_eq!(&wide[..wide.len() - 1], raw.as_slice());
    }
}
