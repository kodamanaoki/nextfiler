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
use crate::infrastructure::process_launch::{push_quoted, spawn_detached, to_wide};
use std::path::Path;
use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;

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

/// `candidate` を `dir` で起動するためのコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる（理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。
fn command_line_for(candidate: &TerminalCandidate, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = candidate.program.encode_utf16().collect();
    if candidate.dir_as_arg {
        command_line.extend(" -d ".encode_utf16());
        push_quoted(&mut command_line, dir.as_os_str());
    }
    command_line.push(0);
    command_line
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
///
/// `CREATE_NEW_CONSOLE` を付けるのはこの経路だけ。開くのがコンソールアプリなので、
/// 付けないと NextFiler 自身のコンソール（あれば）を掴んでしまう。
fn launch(candidate: &TerminalCandidate, dir: &Path) -> windows::core::Result<()> {
    let mut command_line = command_line_for(candidate, dir);
    let directory = to_wide(dir.as_os_str());
    spawn_detached(&mut command_line, Some(&directory), CREATE_NEW_CONSOLE)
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
    ///
    /// 引用規則そのものの検証は [`process_launch`](crate::infrastructure::process_launch) に
    /// あるので、ここでは**この経路が実際にその規則を通っている**ことだけを見る。
    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        let command_line = command_line_for(&CANDIDATES[0], Path::new(r"C:\"));
        assert_eq!(text(&command_line), r#"wt.exe -d "C:\\""#);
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
        expected.extend("\\\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
