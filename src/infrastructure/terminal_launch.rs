//! カレントフォルダーを作業ディレクトリにしてターミナルを起動する（#877）。
//!
//! 起動先は優先順に Windows Terminal → PowerShell 7（`pwsh`）→ Windows PowerShell
//! （`powershell`）。未インストールの判定は**起動の失敗**で行う（`wt.exe` は
//! `%LOCALAPPDATA%\Microsoft\WindowsApps` のアプリ実行エイリアスとして PATH 上に残るため、
//! ファイルの存在で判定すると未インストール環境で誤検出する）。
//!
//! 起動は [`CreateProcessW`] を直接呼ぶ。より短く書ける 2 つの手段は実機で確かめたうえで
//! 退けている:
//!
//! - **`std::process::Command`**: 標準ハンドルを継承させる（継承時に `STARTF_USESTDHANDLES` を
//!   立てる）ため、NextFiler をコンソールから起動していると（`cargo run` 等）**開いた
//!   シェルの入出力が起動元の端末へ流れ込む**。同条件の A/B で、`Command` 版では起動元の
//!   コンソールに子シェルのプロンプトが現れ、`bInheritHandles = FALSE` の本実装では
//!   現れないことを確認した。GUI 起動時（コンソール無し）は逆に、継承した無効なハンドルを
//!   掴んだシェルが `CREATE_NEW_CONSOLE` で開いた新しいコンソールを使えない。
//! - **`ShellExecuteW`**（`external_open.rs` と同じ手）: 何も起動できなかった場合でも 32 より
//!   大きい値（＝成功）を返すことがあり（実測）、**フォールバックの判断材料にならない**。
//!
//! なお `CreateProcessW` に渡す `lpApplicationName` は `None` にする。実行ファイルの検索を
//! OS に任せることで、`wt.exe` のアプリ実行エイリアス（0 バイトの reparse point）も解決される。
//!
//! `wt.exe` にだけ作業ディレクトリを `-d` 引数で渡すのは、`wt.exe` が端末そのものではなく
//! **起動役**で、`lpCurrentDirectory` を引き継がず既定プロファイルの開始ディレクトリで
//! 開くため。`pwsh` / `powershell` は `lpCurrentDirectory` をそのまま作業ディレクトリにする。

use crate::domain::error::AppError;
use std::path::Path;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR};

/// 起動を試みるターミナルの 1 候補。
pub struct TerminalCandidate {
    /// 実行ファイル名。パス解決は `CreateProcessW` に委ねる（アプリ実行エイリアスも解決される）。
    pub program: &'static str,
    /// 作業ディレクトリを引数（`-d <dir>`）でも渡す必要があるか（Windows Terminal のみ）。
    pub dir_as_arg: bool,
}

/// 起動を試みる順。前から順に起動を試し、最初に成功したものを使う。
pub const CANDIDATES: &[TerminalCandidate] = &[
    TerminalCandidate {
        program: "wt.exe",
        dir_as_arg: true,
    },
    TerminalCandidate {
        program: "pwsh.exe",
        dir_as_arg: false,
    },
    TerminalCandidate {
        program: "powershell.exe",
        dir_as_arg: false,
    },
];

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// `candidate` を `dir` で起動するためのコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる。Windows のファイル名は
/// 妥当な UTF-16 とは限らず（未対のサロゲートを含みうる）、`to_string_lossy()` を挟むと
/// U+FFFD へ置換されて別のパスになってしまう。
fn command_line_for(candidate: &TerminalCandidate, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = candidate.program.encode_utf16().collect();
    if candidate.dir_as_arg {
        command_line.extend(" -d ".encode_utf16());
        push_quoted(&mut command_line, dir);
    }
    command_line.push(0);
    command_line
}

/// Win32 の引用規則で引数 1 個を囲んで `out` へ足す。
///
/// 閉じ引用符の直前の `\` は引用符をエスケープしてしまうため、そこだけ倍にする
/// （`C:\` → `"C:\\"`）。これを怠るとドライブ直下や末尾が `\` のパスで
/// `CommandLineToArgvW` が引用符を食べ、`wt.exe` に壊れたパスが渡る。
fn push_quoted(out: &mut Vec<u16>, value: &Path) {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = value.as_os_str().encode_wide().collect();
    let trailing = wide.iter().rev().take_while(|&&c| c == BACKSLASH).count();

    out.push(QUOTE);
    out.extend_from_slice(&wide);
    out.extend(std::iter::repeat_n(BACKSLASH, trailing));
    out.push(QUOTE);
}

/// `dir` を作業ディレクトリとしてターミナルを開く。
///
/// 候補を順に試し、どれも起動できなければ [`AppError::ExternalOpenFailed`] を返す。
/// 呼び出し側は無反応にせずトーストで知らせること。
pub fn open_terminal_at(dir: &Path) -> Result<(), AppError> {
    for candidate in CANDIDATES {
        match launch(candidate, dir) {
            Ok(()) => {
                log::info!(
                    "open_terminal_at: {} で起動 ({})",
                    candidate.program,
                    dir.display()
                );
                return Ok(());
            }
            Err(error) => {
                log::debug!(
                    "open_terminal_at: {} を起動できず ({error})",
                    candidate.program
                );
            }
        }
    }

    // 通知は「外部アプリの起動失敗」（`error-external-open`）へ合流させる。文言が
    // 「対応するアプリがインストールされているか確認してください」なので、
    // 差し込むのは実行ファイル名ではなくユーザーが探せる製品名にする。
    log::warn!("open_terminal_at: 起動できるターミナルが無い");
    Err(AppError::ExternalOpenFailed(
        "Windows Terminal / PowerShell".to_string(),
    ))
}

/// 1 候補を起動する。未インストールなら `CreateProcessW` が失敗する。
fn launch(candidate: &TerminalCandidate, dir: &Path) -> windows::core::Result<()> {
    // `CreateProcessW` はコマンドラインバッファを書き換えることがあるため可変で渡す。
    let mut command_line = command_line_for(candidate, dir);
    let directory = to_wide(dir.as_os_str());

    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: 2 つのワイド文字列は null 終端で、呼び出し中は生存している。
    //         `lpApplicationName` を `None` にして PATH 解決（＝アプリ実行エイリアスの解決）を
    //         OS に任せる。ハンドルは継承させない（`false`）ので、開いたシェルの入出力が
    //         NextFiler の標準ハンドルへ流れ込まず、コンソールアプリは自前のコンソールを持つ。
    let result = unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE,
            None,
            PCWSTR(directory.as_ptr()),
            &startup_info,
            &mut process_info,
        )
    };

    if result.is_ok() {
        // 端末はユーザーが閉じるまで生きるので待たない。こちらが持つハンドルだけ閉じる
        // （閉じないとプロセスオブジェクトが終了後も解放されない）。
        // SAFETY: 成功時にだけ返る、まだ閉じていない有効なハンドル。
        unsafe {
            let _ = CloseHandle(process_info.hProcess);
            let _ = CloseHandle(process_info.hThread);
        }
    }
    result
}

/// ワイド文字列（NUL 終端）へ変換する。`String` を経由しないので、妥当な UTF-16 でない
/// ファイル名も欠落しない。
fn to_wide(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NUL 終端のコマンドラインを、比較しやすいよう文字列へ戻す。
    /// 妥当な UTF-16 でない入力を扱うテストだけは `Vec<u16>` のまま突き合わせる。
    fn text(command_line: &[u16]) -> String {
        assert_eq!(command_line.last(), Some(&0), "NUL 終端であること");
        String::from_utf16(&command_line[..command_line.len() - 1]).expect("妥当な UTF-16")
    }

    /// 候補の並びは「Windows Terminal → PowerShell 7 → Windows PowerShell」（#877）。
    /// 逆順になると、Windows Terminal がある環境でも素の PowerShell が開いてしまう。
    #[test]
    fn candidates_are_ordered_from_the_most_preferred() {
        let programs: Vec<_> = CANDIDATES.iter().map(|c| c.program).collect();
        assert_eq!(programs, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// Windows Terminal には `-d <dir>` を渡す。`lpCurrentDirectory` だけでは既定プロファイルの
    /// 開始ディレクトリで開いてしまうため。
    #[test]
    fn windows_terminal_receives_the_directory_as_an_argument() {
        let command_line = command_line_for(&CANDIDATES[0], Path::new(r"C:\work\project"));
        assert_eq!(text(&command_line), r#"wt.exe -d "C:\work\project""#);
    }

    /// PowerShell 系は引数を取らない（`lpCurrentDirectory` だけで開始位置が決まる）。
    #[test]
    fn powershell_takes_no_arguments() {
        for candidate in &CANDIDATES[1..] {
            let command_line = command_line_for(candidate, Path::new(r"C:\work\project"));
            assert_eq!(
                text(&command_line),
                candidate.program,
                "{} に引数を渡さない",
                candidate.program
            );
        }
    }

    /// 末尾の `\` は倍にして閉じ引用符を守る。`"C:\"` のままでは `CommandLineToArgvW` が
    /// 引用符をエスケープ済みとみなし、`wt.exe` へ `C:"` が渡る（ドライブ直下で必ず起きる）。
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        let quoted = |path: &str| {
            let mut out = Vec::new();
            push_quoted(&mut out, Path::new(path));
            String::from_utf16(&out).expect("妥当な UTF-16")
        };

        assert_eq!(quoted(r"C:\"), r#""C:\\""#);
        assert_eq!(quoted(r"C:\dir\"), r#""C:\dir\\""#);
        // 途中の `\` はそのまま。
        assert_eq!(quoted(r"C:\dir\sub"), r#""C:\dir\sub""#);
        // 空白を含むパスは引用符で守られる。
        assert_eq!(quoted(r"C:\Program Files\x"), r#""C:\Program Files\x""#);
    }

    /// UNC 共有（`\\server\share`）もそのまま渡す（#877）。Windows Terminal は UNC を
    /// 開始ディレクトリにできるため、ローカルドライブと同じ扱いでよい。先頭の `\\` は
    /// 引用符の直前ではないので倍にしない。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for(&CANDIDATES[0], Path::new(r"\\server\share\docs"));
        assert_eq!(text(&command_line), r#"wt.exe -d "\\server\share\docs""#);
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）も欠落させない（レビュー指摘 P2）。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、`wt.exe` にも
    /// `lpCurrentDirectory` にも**存在しない別のパス**が渡って全候補の起動が失敗する。
    #[test]
    fn lone_surrogates_in_folder_names_survive() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\`
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x005C];
        let dir = OsString::from_wide(&raw);

        let command_line = command_line_for(&CANDIDATES[0], Path::new(&dir));

        let mut expected: Vec<u16> = "wt.exe -d \"".encode_utf16().collect();
        expected.extend_from_slice(&raw);
        // 末尾の `\` を倍にしてから閉じる。
        expected.extend_from_slice(&[BACKSLASH, QUOTE, 0]);
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
