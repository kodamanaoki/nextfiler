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

/// `candidate` を `dir` で起動するためのコマンドライン。
fn command_line_for(candidate: &TerminalCandidate, dir: &Path) -> String {
    if candidate.dir_as_arg {
        format!(
            "{} -d {}",
            candidate.program,
            quote_argument(&dir.to_string_lossy())
        )
    } else {
        candidate.program.to_string()
    }
}

/// Win32 の引用規則で引数 1 個を囲む。
///
/// 閉じ引用符の直前の `\` は引用符をエスケープしてしまうため、そこだけ倍にする
/// （`C:\` → `"C:\\"`）。これを怠るとドライブ直下や末尾が `\` のパスで
/// `CommandLineToArgvW` が引用符を食べ、`wt.exe` に壊れたパスが渡る。
fn quote_argument(value: &str) -> String {
    let trailing = value.len() - value.trim_end_matches('\\').len();
    format!("\"{}{}\"", value, "\\".repeat(trailing))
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
    let mut command_line = wide(&command_line_for(candidate, dir));
    let directory = wide(&dir.to_string_lossy());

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

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            command_line_for(&CANDIDATES[0], Path::new(r"C:\work\project")),
            r#"wt.exe -d "C:\work\project""#
        );
    }

    /// PowerShell 系は引数を取らない（`lpCurrentDirectory` だけで開始位置が決まる）。
    #[test]
    fn powershell_takes_no_arguments() {
        for candidate in &CANDIDATES[1..] {
            assert_eq!(
                command_line_for(candidate, Path::new(r"C:\work\project")),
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
        assert_eq!(quote_argument(r"C:\"), r#""C:\\""#);
        assert_eq!(quote_argument(r"C:\dir\"), r#""C:\dir\\""#);
        // 途中の `\` はそのまま。
        assert_eq!(quote_argument(r"C:\dir\sub"), r#""C:\dir\sub""#);
        // 空白を含むパスは引用符で守られる。
        assert_eq!(
            quote_argument(r"C:\Program Files\x"),
            r#""C:\Program Files\x""#
        );
    }

    /// UNC 共有（`\\server\share`）もそのまま渡す（#877）。Windows Terminal は UNC を
    /// 開始ディレクトリにできるため、ローカルドライブと同じ扱いでよい。先頭の `\\` は
    /// 引用符の直前ではないので倍にしない。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        assert_eq!(
            command_line_for(&CANDIDATES[0], Path::new(r"\\server\share\docs")),
            r#"wt.exe -d "\\server\share\docs""#
        );
    }
}
