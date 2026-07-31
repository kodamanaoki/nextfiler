//! カレントフォルダーを作業ディレクトリにしてターミナルを起動する（#877）。
//!
//! 起動先は優先順に Windows Terminal → PowerShell 7（`pwsh`）→ Windows PowerShell
//! （`powershell`）。**未インストールの判定は `spawn()` の失敗**で行う。`wt.exe` は
//! `%LOCALAPPDATA%\Microsoft\WindowsApps` のアプリ実行エイリアスとして PATH 上にあり、
//! ストアアプリを消すとエイリアスは残ったまま `CreateProcessW` が失敗するため、
//! 「ファイルの存在」で先に判定すると未インストール環境で誤検出する。
//!
//! `wt.exe` にだけ `-d <dir>` を渡すのは、`wt.exe` が端末そのものではなく**起動役**で、
//! 自身の作業ディレクトリを引き継がず既定プロファイルの開始ディレクトリで開くため。
//! `pwsh` / `powershell` は素直にプロセスの作業ディレクトリを引き継ぐ。

use crate::domain::error::AppError;
use std::path::Path;
use std::process::Command;

/// 起動を試みるターミナルの 1 候補。
pub struct TerminalCandidate {
    /// 実行ファイル名。PATH 解決に委ねる（Windows Terminal はアプリ実行エイリアス経由）。
    pub program: &'static str,
    /// 作業ディレクトリを引数（`-d <dir>`）でも渡す必要があるか（Windows Terminal のみ）。
    pub dir_as_arg: bool,
}

/// 起動を試みる順。前から順に `spawn()` し、最初に成功したものを使う。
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

/// 新しいコンソールウィンドウを割り当てる（`CREATE_NEW_CONSOLE`）。
///
/// NextFiler 自身にコンソールが付いている状態（ターミナルから起動した場合）では、
/// 既定だと子のコンソールアプリが**親のコンソールを継承**して起動元の端末に出てしまう。
/// 明示しておけば、どちらの起動経路でも独立したウィンドウが開く。
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// `candidate` を `dir` で起動するための [`Command`] を組み立てる（起動はしない）。
pub fn build_command(candidate: &TerminalCandidate, dir: &Path) -> Command {
    use std::os::windows::process::CommandExt;

    let mut command = Command::new(candidate.program);
    if candidate.dir_as_arg {
        command.arg("-d").arg(dir);
    }
    command.current_dir(dir);
    command.creation_flags(CREATE_NEW_CONSOLE);
    command
}

/// `dir` を作業ディレクトリとしてターミナルを開く。
///
/// 候補を順に試し、どれも起動できなければ [`AppError::ExternalOpenFailed`] を返す。
/// 呼び出し側は無反応にせずトーストで知らせること。
pub fn open_terminal_at(dir: &Path) -> Result<(), AppError> {
    let mut last_error = None;

    for candidate in CANDIDATES {
        match build_command(candidate, dir).spawn() {
            Ok(_child) => {
                // 子プロセスは待たない（端末はユーザーが閉じるまで生きる）。`Child` を捨てても
                // Windows ではゾンビが残らない（ハンドルが閉じるだけ）。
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
                last_error = Some(error);
            }
        }
    }

    // 通知は「外部アプリの起動失敗」（`error-external-open`）へ合流させる。文言が
    // 「対応するアプリがインストールされているか確認してください」なので、
    // 差し込むのは実行ファイル名ではなくユーザーが探せる製品名にする。
    log::warn!("open_terminal_at: 起動できるターミナルが無い ({last_error:?})");
    Err(AppError::ExternalOpenFailed(
        "Windows Terminal / PowerShell".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn args_of(command: &Command) -> Vec<&OsStr> {
        command.get_args().collect()
    }

    /// 候補の並びは「Windows Terminal → PowerShell 7 → Windows PowerShell」（#877）。
    /// 逆順になると、Windows Terminal がある環境でも素の PowerShell が開いてしまう。
    #[test]
    fn candidates_are_ordered_from_the_most_preferred() {
        let programs: Vec<_> = CANDIDATES.iter().map(|c| c.program).collect();
        assert_eq!(programs, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// Windows Terminal には `-d <dir>` を渡す。作業ディレクトリの継承だけでは既定
    /// プロファイルの開始ディレクトリで開いてしまうため。
    #[test]
    fn windows_terminal_receives_the_directory_as_an_argument() {
        let dir = Path::new(r"C:\work\project");
        let command = build_command(&CANDIDATES[0], dir);

        assert_eq!(command.get_program(), OsStr::new("wt.exe"));
        assert_eq!(args_of(&command), vec![OsStr::new("-d"), dir.as_os_str()]);
        assert_eq!(command.get_current_dir(), Some(dir));
    }

    /// PowerShell 系は引数を取らず、作業ディレクトリの継承だけで開始位置が決まる。
    /// 余計な `-Command` を足すと `$PWD` は同じでも履歴やプロファイルの挙動が変わる。
    #[test]
    fn powershell_only_inherits_the_working_directory() {
        let dir = Path::new(r"C:\work\project");
        for candidate in &CANDIDATES[1..] {
            let command = build_command(candidate, dir);
            assert!(
                args_of(&command).is_empty(),
                "{} に引数を渡さない",
                candidate.program
            );
            assert_eq!(command.get_current_dir(), Some(dir));
        }
    }

    /// UNC 共有（`\\server\share`）もそのまま渡す（#877）。Windows Terminal は UNC を
    /// 開始ディレクトリにできるため、ローカルドライブと同じ扱いでよい。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let dir = Path::new(r"\\server\share\docs");
        let command = build_command(&CANDIDATES[0], dir);
        assert_eq!(args_of(&command), vec![OsStr::new("-d"), dir.as_os_str()]);
    }
}
