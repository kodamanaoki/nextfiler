//! カレントフォルダーを作業ディレクトリにしてターミナルを起動する（#877）。
//!
//! 起動先は優先順に Windows Terminal → PowerShell 7（`pwsh`）→ Windows PowerShell
//! （`powershell`）。未インストールの判定は**起動の失敗**で行う（`wt.exe` は
//! `%LOCALAPPDATA%\Microsoft\WindowsApps` のアプリ実行エイリアスとして PATH 上に残るため、
//! ファイルの存在で判定すると未インストール環境で誤検出する）。
//!
//! # OS の「既定のターミナル アプリ」への追従（#1503）
//!
//! Windows 11 は、コンソールアプリが新しいコンソールを起こしたときのホストを OS が差し替える
//! （**コンソールの引き渡し**）。したがって `pwsh` / `powershell` を `CREATE_NEW_CONSOLE` で
//! 起こせば、ホストは利用者が設定した既定のターミナルになる——conhost でも、引き渡しに対応した
//! サードパーティ端末でも。**`wt.exe` を先頭に置くことがこの仕組みを迂回していた**のが #1503。
//!
//! ただし `wt.exe` を単に外すと 2 つ退行する。`wt.exe` は Windows Terminal の**既定プロファイル**
//! で開くのに対し引き渡しでは渡した `pwsh` がそのまま載ること、そして Windows 10 には引き渡しの
//! 仕組みが無く Windows Terminal 利用者が常に conhost になること。そこで
//! [`prefers_windows_terminal`] で「`wt.exe` を試してよいか」だけを決め、既定が明示的に
//! Windows Terminal 以外のときにこの候補を飛ばす。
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
use crate::infrastructure::registry::RegKey;
use std::path::Path;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;

/// Windows Terminal の実行ファイル名。候補表と「飛ばす候補」の指定で同じ綴りを使う。
const WINDOWS_TERMINAL: &str = "wt.exe";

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
        program: WINDOWS_TERMINAL,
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

/// 「既定のターミナル アプリ」の設定が置かれるキー（`HKEY_CURRENT_USER` 配下）。
///
/// `%%` はキー名の一部（環境変数の展開ではない）。Windows Terminal の `AppxManifest.xml` が
/// このキーを `virtualization:ExcludedKey` に挙げている＝パッケージごとの仮想レジストリではなく
/// **ここが設定の実体**であることが確かめられる。
const DELEGATION_KEY: &str = r"Console\%%Startup";

/// ターミナル側の引き渡し先を指す値の名前。コンソール側の `DelegationConsole` と対で書かれるが、
/// ここが見たいのは「どのターミナルが載るか」なのでターミナル側だけを読む。
const DELEGATION_TERMINAL: &str = "DelegationTerminal";

/// 「Windows に決定させる」＝**端末を選んでいない**ことを表す値（2026-08-13 に設定 UI を
/// 切り替えながらレジストリを読んで実測）。同じ実測で「Windows コンソール ホスト」は
/// `{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}` という別の CLSID だと分かっている——
/// **ゼロ GUID をコンソール ホストと読むと、設定を一度も触っていない環境まで巻き込む。**
const NO_EXPLICIT_CHOICE: &str = "00000000-0000-0000-0000-000000000000";

/// この値が設定されていれば `wt.exe` を直接起動してよい。
///
/// 波括弧の有無と大文字小文字は問わない（[`prefers_windows_terminal`] で正規化する）。
const WINDOWS_TERMINAL_ALLOWED: &[&str] = &[
    // Windows Terminal（安定版）が `com.microsoft.windows.console.host` 拡張で登録する
    // terminal 側の CLSID（`AppxManifest.xml` の実測）。
    "E12CFF52-A866-4C77-9A90-F570A7AA2C6B",
    NO_EXPLICIT_CHOICE,
];

/// `HKCU\Console\%%Startup\DelegationTerminal` を読む。未設定なら `None`。
///
/// キーごと無い環境（引き渡しの仕組みが無い Windows 10 など）でも `None` になる。
fn delegation_terminal() -> Option<String> {
    RegKey::open(HKEY_CURRENT_USER, DELEGATION_KEY)?.read_string(DELEGATION_TERMINAL)
}

/// 設定値から「`wt.exe` を候補に含めてよいか」を決める。
///
/// 見ているのは「利用者が**明示的に**別の端末を選んだか」だけ。
///
/// - `None`（値もキーも無い＝引き渡しの仕組みが無い Windows 10 など）: **含める**。
/// - [`NO_EXPLICIT_CHOICE`]（「Windows に決定させる」）: **含める**。端末を選んでいない状態まで
///   OS の判断へ委ねると、**設定を触っていない環境の挙動が変わってしまう**（この開発機では
///   引き渡し先が conhost だと実測）。#1503 が直したいのは「変更したのに反映されない」ほうで、
///   触っていない人の既定を変えることではない。
/// - Windows Terminal の CLSID: 含める。`wt.exe` 経由なら既定プロファイルで開ける。
/// - それ以外（コンソール ホストを明示、サードパーティ端末）: **含めない**。
///   `pwsh` / `powershell` を新しいコンソールで起こし、ホストの選択は OS の引き渡しに任せる。
fn prefers_windows_terminal(delegation_terminal: Option<&str>) -> bool {
    let Some(value) = delegation_terminal else {
        return true;
    };
    let id = value
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    WINDOWS_TERMINAL_ALLOWED
        .iter()
        .any(|allowed| id.eq_ignore_ascii_case(allowed))
}

/// 実際に起動を試す候補列。`prefers_wt` が false なら Windows Terminal を飛ばす。
///
/// 並び順ではなく名前で外す。候補表の順序が変わっても意図がずれない。
fn candidates_for(prefers_wt: bool) -> impl Iterator<Item = &'static TerminalCandidate> {
    CANDIDATES
        .iter()
        .filter(move |candidate| prefers_wt || candidate.program != WINDOWS_TERMINAL)
}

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
    let setting = delegation_terminal();
    let prefers_wt = prefers_windows_terminal(setting.as_deref());
    // 実機での観測点。どちらへ倒れたかは起動したプロセスからは追えない（引き渡し後のホストは
    // 他セッションのものと見分けが付かない）ので、判定材料と決定をここに残す。
    log::info!(
        "open_terminal_at: 既定ターミナル={} → {} を{}",
        setting.as_deref().unwrap_or("(未設定)"),
        WINDOWS_TERMINAL,
        if prefers_wt { "試す" } else { "飛ばす" }
    );

    for candidate in candidates_for(prefers_wt) {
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
    // 差し込むのは実行ファイル名ではなくユーザーが探せる製品名にする。**試していない製品は
    // 挙げない**——既定がコンソール ホストで `wt.exe` を飛ばしたのに Windows Terminal を
    // 探させるのは誤った案内になる。
    log::warn!("open_terminal_at: 起動できるターミナルが無い");
    Err(AppError::ExternalOpenFailed(
        failure_message(prefers_wt).to_string(),
    ))
}

/// 全候補が起動できなかったときにトーストへ差し込む製品名。試した候補だけを挙げる。
fn failure_message(prefers_wt: bool) -> &'static str {
    if prefers_wt {
        "Windows Terminal / PowerShell"
    } else {
        "PowerShell"
    }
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

    /// 「Windows コンソール ホスト」を**明示的に**選んだときの値（2026-08-13 に設定 UI を
    /// 切り替えて実測）。ゼロ GUID ではないことがこの Issue の肝。
    const CONSOLE_HOST: &str = "{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}";

    /// 設定が読めないとき（未設定・キーが無い Windows 10 など）は現行どおり `wt.exe` から
    /// 試す（#1503）。ここを false にすると、引き渡しの仕組みが無い環境で Windows Terminal
    /// 利用者が常に conhost になる。
    #[test]
    fn missing_setting_keeps_windows_terminal_first() {
        assert!(prefers_windows_terminal(None));
    }

    /// 「Windows に決定させる」（ゼロ GUID）＝端末を選んでいない状態も `wt.exe` から試す。
    ///
    /// **これを飛ばす側に入れると、設定を一度も触っていない環境の挙動まで変わる**（この開発機
    /// では引き渡し先が conhost だと実測済み）。#1503 が直すのは「変更したのに反映されない」
    /// ほうで、触っていない人の既定ではない。
    #[test]
    fn let_windows_decide_keeps_windows_terminal_first() {
        assert!(prefers_windows_terminal(Some(
            "{00000000-0000-0000-0000-000000000000}"
        )));
    }

    /// 既定が Windows Terminal なら `wt.exe` を使う（既定プロファイルで開くため）。
    /// 波括弧の有無・大文字小文字・前後の空白は問わない——レジストリの綴りは環境によって
    /// 揺れうるので、1 形だけに合わせると追従が黙って切れる。
    #[test]
    fn windows_terminal_clsid_keeps_windows_terminal_first() {
        for value in [
            "{E12CFF52-A866-4C77-9A90-F570A7AA2C6B}",
            "e12cff52-a866-4c77-9a90-f570a7aa2c6b",
            "  {e12cff52-A866-4C77-9A90-F570A7AA2C6B}  ",
        ] {
            assert!(
                prefers_windows_terminal(Some(value)),
                "{value} は Windows Terminal"
            );
        }
    }

    /// 既定に Windows コンソール ホストを**選んだ**なら `wt.exe` を飛ばす（#1503 の本体）。
    /// 飛ばして `pwsh` を新しいコンソールで起こすと、ホストは OS の引き渡しが conhost に決める。
    #[test]
    fn console_host_clsid_skips_windows_terminal() {
        assert!(!prefers_windows_terminal(Some(CONSOLE_HOST)));
        // 小文字・波括弧なしでも同じ判定であること（レジストリの綴りに依存しない）。
        assert!(!prefers_windows_terminal(Some(
            "b23d10c0-e52e-411e-9d5b-c09fdf709c7d"
        )));
    }

    /// 見知らぬ CLSID（サードパーティ端末・Windows Terminal Preview など）も飛ばす側。
    /// `wt.exe` で開くと利用者が選んだ端末とは別の端末が出るため、引き渡しに任せる。
    #[test]
    fn unknown_clsid_skips_windows_terminal() {
        assert!(!prefers_windows_terminal(Some(
            "{DEADBEEF-0000-0000-0000-000000000000}"
        )));
    }

    /// 飛ばすのは Windows Terminal だけで、PowerShell 側の並びは変えない。
    #[test]
    fn skipping_windows_terminal_leaves_the_powershell_order() {
        let tried =
            |prefers_wt| -> Vec<&str> { candidates_for(prefers_wt).map(|c| c.program).collect() };
        assert_eq!(tried(true), vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
        assert_eq!(tried(false), vec!["pwsh.exe", "powershell.exe"]);
    }

    /// 全滅時のトーストには**試した製品だけ**を挙げる。`wt.exe` を飛ばしたのに
    /// Windows Terminal を探させるのは誤った案内。
    #[test]
    fn failure_message_names_only_what_was_tried() {
        assert!(failure_message(true).contains("Windows Terminal"));
        assert!(!failure_message(false).contains("Windows Terminal"));
        assert!(failure_message(false).contains("PowerShell"));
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
