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
//!
//! # 管理者として開く（#1360）
//!
//! 昇格だけは `CreateProcessW` では起こせない（昇格は AppInfo サービスが仲介するため、
//! シェルの `runas` verb を通す必要がある）。そこで [`open_admin_terminal_at`] だけが
//! `ShellExecuteExW` を使う。候補表と [`prefers_windows_terminal`] は通常版と共有する。
//!
//! この経路の肝は**フォールバックを打ち切る条件**で、失敗の分類は
//! [`classify_failure`] に集約してある。「居ない」以外で次候補へ進むと、UAC の同意ダイアログが
//! 候補の数だけ連続で出る。
//!
//! 実機で確かめた 2 点（2026-08-14）:
//!
//! - **`wt.exe` のアプリ実行エイリアスは `runas` でも解決される**（昇格した Windows Terminal が
//!   開き、非昇格プロセスからは `OpenProcess` が拒否された）。作業ディレクトリも届いている
//!   （NextFiler を落としたあとも対象フォルダーだけが削除できず、対照のフォルダーは消せた）。
//! - **既に昇格した Windows Terminal が動いていると、2 回目は同意を求めずそこへ載る**。
//!   `wt.exe` が既存の昇格インスタンスへ引き渡すためで、こちらの分岐とは無関係。
//!   キャンセルの検証をするときは、先に昇格 WT が居ないことを確かめないと**測れていない緑**になる。

use crate::domain::error::AppError;
use crate::infrastructure::elevation_trust;
use crate::infrastructure::local_filesystem::win32_error_codes::win32_code;
use crate::infrastructure::process_launch::{
    push_quoted, resolve_program, spawn_detached, to_wide,
};
use crate::infrastructure::registry::RegKey;
use std::ffi::OsStr;
use std::path::Path;
use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_NO_ASSOCIATION, ERROR_PATH_NOT_FOUND,
};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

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

/// 解決済みの `program`（絶対パス）を `dir` で起動するためのコマンドライン（NUL 終端）。
///
/// パスは `String` を経由せず **UTF-16 のまま**組み立てる（理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。
///
/// **実行ファイルのパスも引用する**。解決先には空白が入りうるので
/// （`C:\Program Files\PowerShell\7\pwsh.exe`）、裸で置くと `C:\Program` を起動しようとする。
fn command_line_for(program: &OsStr, candidate: &TerminalCandidate, dir: &Path) -> Vec<u16> {
    let mut command_line: Vec<u16> = Vec::new();
    push_quoted(&mut command_line, program);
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

/// 1 候補を起動する。未インストールなら解決に失敗するか、`CreateProcessW` が失敗する。
///
/// 実行ファイルは [`resolve_program`] で**現在ディレクトリを見ずに**絶対パスへ解決してから
/// 渡す（理由は [`process_launch`](crate::infrastructure::process_launch)）。解決できない＝
/// その候補が居ないということなので、呼び出し側は次の候補へ進んでよい。
///
/// `CREATE_NEW_CONSOLE` を付けるのはこの経路だけ。開くのがコンソールアプリなので、
/// 付けないと NextFiler 自身のコンソール（あれば）を掴んでしまう。
fn launch(candidate: &TerminalCandidate, dir: &Path) -> windows::core::Result<()> {
    let Some(program) = resolve_program(candidate.program) else {
        return Err(windows::core::Error::from_hresult(
            windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0),
        ));
    };
    let mut command_line = command_line_for(&program, candidate, dir);
    let directory = to_wide(dir.as_os_str());
    spawn_detached(&mut command_line, Some(&directory), CREATE_NEW_CONSOLE)
}

// ===== 管理者として開く（#1360）=====
//
// 昇格だけは [`CreateProcessW`] では起こせない（昇格は AppInfo サービスが仲介するので、
// シェルの `runas` verb を通す必要がある）。そのため**この経路だけ** `ShellExecuteExW` を使う。
// 候補表と [`prefers_windows_terminal`] は通常版と共有する——分けると #1503 の
// 「既定のターミナル アプリへの追従」が管理者側だけ黙って切れる。

/// 昇格ターミナルの起動結果（#1360）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalLaunch {
    /// 起動した。
    Started,
    /// UAC の同意ダイアログで「いいえ」が選ばれた。**失敗ではない**ので、呼び出し側は
    /// 何も通知しない（Explorer も同じ）。
    Cancelled,
}

/// 昇格起動を 1 候補試した結果。**フォールバックを続けてよいか**がここで決まる。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attempt {
    /// 起動した。
    Started,
    /// その候補が居ない（未インストール）。次の候補を試してよい。
    Missing,
    /// 居るが、実体を**非管理者が差し替えられる**（#1360 / PR #1629）。昇格には使わず
    /// 次の候補を試す。UAC は出していないので、続けても同意ダイアログは増えない。
    Untrusted,
    /// 利用者が UAC で拒否した。打ち切る（通知もしない）。
    Cancelled,
    /// それ以外の失敗。打ち切って理由を通知する。
    Failed(String),
}

/// `ShellExecuteExW` の失敗を [`Attempt`] へ写す。`win32_code` は `GetLastError` 相当の値で、
/// 取り出しは [`win32_code`](crate::infrastructure::local_filesystem::win32_error_codes::win32_code)
/// が唯一の入口（HRESULT を素のまま比べると分岐が丸ごと死ぬ。#1673）。
///
/// **既知の「居ない」だけを次へ進める**のがこの関数の設計で、分からない失敗は打ち切る側に
/// 倒してある。`runas` のフォールバックで最も避けたい壊れ方は「UAC の同意ダイアログが候補の
/// 数だけ連続で出る」ことで、未知の失敗を素通しするとそこへ落ちる。逆に倒した場合の損は
/// 「昇格できるはずの候補を試さない」だけで、しかも未インストールは
/// [`ERROR_FILE_NOT_FOUND`] としてここに明示されている。
///
/// 2026-08-14 に実機で測った値（`ShellExecuteExW` + `runas` を直に叩いたもの）:
///
/// - 実在しない実行ファイル → `GetLastError` / `hInstApp` とも **2**（[`ERROR_FILE_NOT_FOUND`]）。
///   **同意ダイアログは出ない**（存在確認が先に終わるため）＝「居ない」を次へ進めても
///   UAC は増えない。
/// - UAC で「いいえ」 → **1223**（[`ERROR_CANCELLED`]）。ここで打ち切ると 2 つめの
///   同意ダイアログが出ないことを、拒否したあと `pwsh` / `powershell` が試されないことで確認した。
fn classify_failure(win32_code: Option<u32>, message: String) -> Attempt {
    const MISSING: &[u32] = &[
        ERROR_FILE_NOT_FOUND.0,
        ERROR_PATH_NOT_FOUND.0,
        ERROR_NO_ASSOCIATION.0,
    ];
    // `HRESULT_FROM_WIN32` の形でない失敗（COM 由来）は Win32 コードを持たない＝どの分類にも
    // 当たらず [`Attempt::Failed`] へ落ちる。以前はここを 0 で表していたが、0 は
    // `ERROR_SUCCESS` でもあるので「コードが無い」と「成功」が同じ値になっていた。
    let Some(win32_code) = win32_code else {
        return Attempt::Failed(message);
    };
    if MISSING.contains(&win32_code) {
        Attempt::Missing
    } else if win32_code == ERROR_CANCELLED.0 {
        Attempt::Cancelled
    } else {
        Attempt::Failed(message)
    }
}

/// 候補を順に試す本体。`attempt` を差し替えられるので、打ち切りの規則を実 UAC 抜きで
/// 検証できる（UAC はテストから押せない）。
fn run_elevated_chain(
    prefers_wt: bool,
    mut attempt: impl FnMut(&TerminalCandidate) -> Attempt,
) -> Result<TerminalLaunch, AppError> {
    // 「居なかった」のか「信頼できないので使わなかった」のかで、尽きたときの案内が変わる。
    let mut skipped_untrusted = false;
    for candidate in candidates_for(prefers_wt) {
        match attempt(candidate) {
            Attempt::Started => {
                log::info!("open_admin_terminal_at: {} で起動", candidate.program);
                return Ok(TerminalLaunch::Started);
            }
            Attempt::Missing => {
                log::debug!(
                    "open_admin_terminal_at: {} が見つからない",
                    candidate.program
                );
            }
            Attempt::Untrusted => {
                // 実機の観測点。「なぜ WT ではなく PowerShell が開いたのか」がここだけで分かる。
                log::warn!(
                    "open_admin_terminal_at: {} は非管理者が差し替えられるため昇格に使わない",
                    candidate.program
                );
                skipped_untrusted = true;
            }
            Attempt::Cancelled => {
                log::info!(
                    "open_admin_terminal_at: {} の昇格を利用者が拒否",
                    candidate.program
                );
                return Ok(TerminalLaunch::Cancelled);
            }
            Attempt::Failed(message) => {
                log::warn!(
                    "open_admin_terminal_at: {} の昇格に失敗 ({message})",
                    candidate.program
                );
                return Err(AppError::ElevationFailed(message));
            }
        }
    }

    // 信頼できずに飛ばした候補があるなら、「インストールを確認してください」は誤った案内。
    // 実体は在ったのに使わなかったのだから、そう言う（#1360 / PR #1629）。
    if skipped_untrusted {
        log::warn!("open_admin_terminal_at: 信頼できる実体の候補が無い");
        return Err(AppError::ElevationUntrusted);
    }

    // 全候補が「居ない」で尽きた場合だけ、通常版と同じ「インストールを確認してください」へ
    // 合流させる（この文言が正しいのはこの分岐だけ）。
    log::warn!("open_admin_terminal_at: 起動できるターミナルが無い");
    Err(AppError::ExternalOpenFailed(
        failure_message(prefers_wt).to_string(),
    ))
}

/// `dir` を作業ディレクトリとして、管理者としてターミナルを開く（#1360）。
///
/// UAC の同意ダイアログは OS が出す。同意しなかった場合は [`TerminalLaunch::Cancelled`] で
/// 返り、**次の候補へは進まない**（進むと同意ダイアログが候補の数だけ出る）。
pub fn open_admin_terminal_at(dir: &Path) -> Result<TerminalLaunch, AppError> {
    let setting = delegation_terminal();
    let prefers_wt = prefers_windows_terminal(setting.as_deref());
    // 実機での観測点（#1494 / #1503 と同じ形）。昇格後のプロセスは所有者が違うだけで
    // 見分けが付きにくいので、判定材料と決定をここに残す。
    log::info!(
        "open_admin_terminal_at: 既定ターミナル={} → {} を{}",
        setting.as_deref().unwrap_or("(未設定)"),
        WINDOWS_TERMINAL,
        if prefers_wt { "試す" } else { "飛ばす" }
    );

    run_elevated_chain(prefers_wt, |candidate| launch_elevated(candidate, dir))
}

/// `wt.exe` へ渡す引数（NUL 終端）。実行ファイル名は `lpFile` が持つので、ここには載せない。
///
/// 引用規則は通常版と同じ [`push_quoted`] を通す——`wt.exe` は受け取った文字列を
/// `CommandLineToArgvW` で解くので、`ShellExecuteExW` 経由でも末尾の `\` は倍にする必要がある。
fn elevated_parameters(dir: &Path) -> Vec<u16> {
    let mut parameters: Vec<u16> = "-d ".encode_utf16().collect();
    push_quoted(&mut parameters, dir.as_os_str());
    parameters.push(0);
    parameters
}

/// 1 候補を `runas` verb で起動する。
///
/// `lpFile` へ渡すのは [`resolve_program`] が返した**絶対パス**。裸の名前を渡すと
/// 現在ディレクトリを含む探索順で解決され、そこに置かれた同名の exe へ利用者が
/// UAC の同意を与えてしまう（PR #1629 のレビュー指摘。理由は
/// [`process_launch`](crate::infrastructure::process_launch)）。
fn launch_elevated(candidate: &TerminalCandidate, dir: &Path) -> Attempt {
    let Some(program) = resolve_program(candidate.program) else {
        // 探索した場所のどこにも無い＝その候補は居ない。次の候補へ進んでよい。
        return Attempt::Missing;
    };
    // **絶対パスであることは信頼境界にならない**——`PATH` には利用者が書き換えられる
    // ディレクトリが普通に載っている（実測: `wt.exe` の実体は
    // `%LOCALAPPDATA%\Microsoft\WindowsApps` で本人が FullControl）。差し替えられる実体を
    // `runas` に渡すと、利用者は意図した端末のつもりで別のバイナリへ同意することになる。
    if !elevation_trust::is_admin_only_writable(Path::new(&program)) {
        return Attempt::Untrusted;
    }
    let file = to_wide(&program);
    let directory = to_wide(dir.as_os_str());
    let parameters = candidate.dir_as_arg.then(|| elevated_parameters(dir));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // シェルにエラーダイアログを出させない。失敗はこちらがトーストで返す（出させると
        // 「見つからない」候補ごとにモーダルが出て、フォールバックが成立しない）。
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: parameters
            .as_ref()
            .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: `info` は `cbSize` を埋めた有効な `SHELLEXECUTEINFOW`。`lpVerb` は static な
    //         NUL 終端文字列で、`lpFile` / `lpParameters` / `lpDirectory` が指す 3 つの
    //         バッファは NUL 終端かつ呼び出しの間は生存している。
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Attempt::Started,
        Err(error) => classify_failure(win32_code(&error), error.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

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

    /// 解決済みの実行ファイルパス。実環境の解決結果に依存しないよう固定値を使い、
    /// **空白を含む**ものにしておく（`C:\Program Files\PowerShell\7\pwsh.exe` が実在の形）。
    fn program() -> OsString {
        OsString::from(r"C:\Program Files\Fake\term.exe")
    }

    /// **実行ファイルのパスも引用する**（#1360 / PR #1629）。解決先には空白が入りうるので、
    /// 裸で置くと `C:\Program` を起動しようとする。
    #[test]
    fn the_program_path_is_quoted_too() {
        for candidate in CANDIDATES {
            let command_line = command_line_for(&program(), candidate, Path::new(r"C:\work"));
            assert!(
                text(&command_line).starts_with(r#""C:\Program Files\Fake\term.exe""#),
                "{} で実行ファイルを引用していない: {}",
                candidate.program,
                text(&command_line)
            );
        }
    }

    /// Windows Terminal には `-d <dir>` を渡す。`lpCurrentDirectory` だけでは既定プロファイルの
    /// 開始ディレクトリで開いてしまうため。
    #[test]
    fn windows_terminal_receives_the_directory_as_an_argument() {
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"C:\work\project"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\wt\wt.exe" -d "C:\work\project""#
        );
    }

    /// PowerShell 系は引数を取らない（`lpCurrentDirectory` だけで開始位置が決まる）。
    #[test]
    fn powershell_takes_no_arguments() {
        for candidate in &CANDIDATES[1..] {
            let command_line = command_line_for(
                OsStr::new(r"C:\ps\shell.exe"),
                candidate,
                Path::new(r"C:\work"),
            );
            assert_eq!(
                text(&command_line),
                r#""C:\ps\shell.exe""#,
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
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"C:\"),
        );
        assert_eq!(text(&command_line), r#""C:\wt\wt.exe" -d "C:\\""#);
    }

    /// UNC 共有（`\\server\share`）もそのまま渡す（#877）。Windows Terminal は UNC を
    /// 開始ディレクトリにできるため、ローカルドライブと同じ扱いでよい。先頭の `\\` は
    /// 引用符の直前ではないので倍にしない。
    #[test]
    fn unc_paths_are_passed_through_unchanged() {
        let command_line = command_line_for(
            OsStr::new(r"C:\wt\wt.exe"),
            &CANDIDATES[0],
            Path::new(r"\\server\share\docs"),
        );
        assert_eq!(
            text(&command_line),
            r#""C:\wt\wt.exe" -d "\\server\share\docs""#
        );
    }

    // ===== 管理者として開く（#1360）=====

    /// 昇格経路の `wt.exe` へ渡す引数には**実行ファイル名を載せない**（`lpFile` が持つ）。
    /// 通常版の [`command_line_for`] をそのまま渡すと `wt.exe wt.exe -d …` になる。
    #[test]
    fn elevated_parameters_carry_only_the_directory() {
        let parameters = elevated_parameters(Path::new(r"C:\work\project"));
        assert_eq!(text(&parameters), r#"-d "C:\work\project""#);
    }

    /// 引用規則は通常版と同じ経路を通る。`ShellExecuteExW` 経由でも `wt.exe` は受け取った
    /// 文字列を `CommandLineToArgvW` で解くため、末尾の `\` を倍にしないとドライブ直下で壊れる。
    #[test]
    fn elevated_parameters_double_trailing_backslashes() {
        let parameters = elevated_parameters(Path::new(r"C:\"));
        assert_eq!(text(&parameters), r#"-d "C:\\""#);
    }

    /// 未インストールだけが次の候補へ進む。
    #[test]
    fn missing_programs_allow_the_next_candidate() {
        for code in [
            ERROR_FILE_NOT_FOUND.0,
            ERROR_PATH_NOT_FOUND.0,
            ERROR_NO_ASSOCIATION.0,
        ] {
            assert_eq!(
                classify_failure(Some(code), "見つからない".to_string()),
                Attempt::Missing,
                "{code} は未インストール扱い"
            );
        }
    }

    /// UAC で「いいえ」を選んだら打ち切る。
    #[test]
    fn user_refusal_is_classified_as_cancelled() {
        assert_eq!(
            classify_failure(Some(ERROR_CANCELLED.0), "拒否".to_string()),
            Attempt::Cancelled
        );
    }

    /// **分からない失敗は打ち切る側**（[`classify_failure`] の設計）。ここが
    /// [`Attempt::Missing`] に倒れると、昇格が禁止された環境で UAC の同意ダイアログが
    /// 候補の数だけ連続で出る。
    #[test]
    fn unknown_failures_stop_the_chain_instead_of_falling_through() {
        // `ERROR_ACCESS_DENIED`（5）は「居ない」ではないので次へ進めない。
        let attempt = classify_failure(Some(5), "アクセスが拒否されました".to_string());
        assert_eq!(
            attempt,
            Attempt::Failed("アクセスが拒否されました".to_string())
        );
    }

    /// `HRESULT_FROM_WIN32` の形（`0x8007xxxx`）からだけ Win32 コードを取り出す。
    /// COM 由来の HRESULT を Win32 コードと読むと、下位 16 ビットがたまたま
    /// [`ERROR_FILE_NOT_FOUND`] と一致したときに未インストール扱いで次候補へ進んでしまう。
    ///
    /// 取り出しそのものは共有ヘルパー側のテストが押さえている（#1673）。ここが測るのは
    /// **この呼び出し側が実際にそのヘルパーを通していること**——ヘルパーだけを直しても、
    /// 呼び出し側が生 HRESULT を比べ続けていれば分岐は死んだままになる。
    #[test]
    fn win32_code_is_extracted_only_from_win32_facility_hresults() {
        let win32 =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_04C7u32 as i32));
        assert_eq!(win32_code(&win32), Some(ERROR_CANCELLED.0));
        assert_eq!(
            classify_failure(win32_code(&win32), String::new()),
            Attempt::Cancelled
        );

        // `E_INVALIDARG`（0x80070057）は Win32 ファシリティなのでそのまま 0x57。
        let invalid_arg =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0057u32 as i32));
        assert_eq!(win32_code(&invalid_arg), Some(0x57));

        // `E_FAIL`（0x80004005）は Win32 ファシリティではない → コード無し（＝Failed へ落ちる）。
        let e_fail =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005u32 as i32));
        assert_eq!(win32_code(&e_fail), None);
        assert!(matches!(
            classify_failure(win32_code(&e_fail), String::new()),
            Attempt::Failed(_)
        ));
    }

    /// 候補を試した順を記録しながら鎖を回す。
    fn chain_with(outcomes: Vec<Attempt>) -> (Result<TerminalLaunch, AppError>, Vec<&'static str>) {
        let mut tried = Vec::new();
        let mut remaining = outcomes.into_iter();
        let result = run_elevated_chain(true, |candidate| {
            tried.push(candidate.program);
            remaining.next().expect("候補より多く試している")
        });
        (result, tried)
    }

    /// 最初に起動できた候補で止まる。
    #[test]
    fn elevated_chain_stops_at_the_first_started_candidate() {
        let (result, tried) = chain_with(vec![Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe"]);
    }

    /// 未インストールなら次を試す。
    #[test]
    fn elevated_chain_falls_through_missing_candidates() {
        let (result, tried) = chain_with(vec![Attempt::Missing, Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe"]);
    }

    /// **UAC を拒否したら残りの候補を試さない**（#1360 の肝）。ここが通り抜けると、
    /// 「いいえ」を押すたびに次の同意ダイアログが出る。
    #[test]
    fn refusing_uac_does_not_prompt_for_the_remaining_candidates() {
        let (result, tried) = chain_with(vec![Attempt::Cancelled]);
        assert_eq!(result.unwrap(), TerminalLaunch::Cancelled);
        assert_eq!(tried, vec!["wt.exe"], "拒否のあとに別の候補を試している");
    }

    /// 昇格そのものが失敗した場合も打ち切る。通知は
    /// [`AppError::ElevationFailed`]——「インストールを確認してください」ではない。
    #[test]
    fn elevation_failure_stops_the_chain_and_reports_the_reason() {
        let (result, tried) = chain_with(vec![Attempt::Failed("拒否されました".to_string())]);
        assert!(matches!(
            result,
            Err(AppError::ElevationFailed(ref message)) if message == "拒否されました"
        ));
        assert_eq!(tried, vec!["wt.exe"]);
    }

    /// **信頼できない実体は飛ばして次の候補を試す**（#1360 / PR #1629）。
    ///
    /// この機の実測では `wt.exe` の実体が `%LOCALAPPDATA%\Microsoft\WindowsApps` にあり
    /// 本人が FullControl を持つため、管理者ターミナルは `pwsh` へ落ちる。UAC は出していない
    /// ので、続けても同意ダイアログは増えない（`Cancelled` と違って打ち切らない理由）。
    #[test]
    fn untrusted_candidates_are_skipped_and_the_next_one_is_used() {
        let (result, tried) = chain_with(vec![Attempt::Untrusted, Attempt::Started]);
        assert_eq!(result.unwrap(), TerminalLaunch::Started);
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe"]);
    }

    /// 信頼できずに飛ばした末に尽きたら、「インストールを確認してください」ではなく
    /// [`AppError::ElevationUntrusted`]。**実体は在ったのに使わなかった**のだから、
    /// 存在しない原因（未インストール）の調査へ送ってはいけない。
    #[test]
    fn exhausting_untrusted_candidates_does_not_blame_a_missing_install() {
        let (result, tried) = chain_with(vec![
            Attempt::Untrusted,
            Attempt::Untrusted,
            Attempt::Untrusted,
        ]);
        assert!(matches!(result, Err(AppError::ElevationUntrusted)));
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// 「居ない」と「信頼できない」が混ざっても、1 件でも信頼できずに飛ばしていれば
    /// 案内は [`AppError::ElevationUntrusted`] 側。未インストール扱いのほうが強いと
    /// 誤った案内になる。
    #[test]
    fn a_single_untrusted_skip_decides_the_message() {
        let (result, _) = chain_with(vec![Attempt::Untrusted, Attempt::Missing, Attempt::Missing]);
        assert!(matches!(result, Err(AppError::ElevationUntrusted)));
    }

    /// 全候補が未インストールで尽きたときだけ、通常版と同じ「インストールを確認して
    /// ください」（[`AppError::ExternalOpenFailed`]）へ合流する。
    #[test]
    fn exhausting_every_candidate_reports_what_was_tried() {
        let (result, tried) =
            chain_with(vec![Attempt::Missing, Attempt::Missing, Attempt::Missing]);
        assert!(matches!(
            result,
            Err(AppError::ExternalOpenFailed(ref names)) if names == failure_message(true)
        ));
        assert_eq!(tried, vec!["wt.exe", "pwsh.exe", "powershell.exe"]);
    }

    /// 昇格経路も #1503 の「既定のターミナル アプリへの追従」に従う。候補列を通常版と
    /// 共有していることの確認で、分けると管理者側だけ `wt.exe` を開き続ける。
    #[test]
    fn elevated_chain_skips_windows_terminal_when_the_default_is_not_wt() {
        let mut tried = Vec::new();
        let _ = run_elevated_chain(false, |candidate| {
            tried.push(candidate.program);
            Attempt::Missing
        });
        assert_eq!(tried, vec!["pwsh.exe", "powershell.exe"]);
    }

    /// 妥当な UTF-16 でないフォルダー名（未対のサロゲート）も欠落させない（レビュー指摘 P2）。
    ///
    /// `to_string_lossy()` を挟むとサロゲートが U+FFFD へ置換され、`wt.exe` にも
    /// `lpCurrentDirectory` にも**存在しない別のパス**が渡って全候補の起動が失敗する。
    #[test]
    fn lone_surrogates_in_folder_names_survive() {
        use std::os::windows::ffi::OsStringExt;

        // `C:\<未対サロゲート>\`
        let raw = [0x0043, 0x003A, 0x005C, 0xD800, 0x005C];
        let dir = OsString::from_wide(&raw);

        let command_line =
            command_line_for(OsStr::new(r"C:\wt\wt.exe"), &CANDIDATES[0], Path::new(&dir));

        let mut expected: Vec<u16> = r#""C:\wt\wt.exe" -d ""#.encode_utf16().collect();
        expected.extend_from_slice(&raw);
        // 末尾の `\` を倍にしてから閉じる。
        expected.extend("\\\"".encode_utf16().chain(std::iter::once(0)));
        assert_eq!(command_line, expected);
        // 置換文字が混ざっていないこと（U+FFFD）。
        assert!(!command_line.contains(&0xFFFD));
    }
}
